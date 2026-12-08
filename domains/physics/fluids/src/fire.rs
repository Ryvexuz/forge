use crate::config::{FluidsConfig, validate_physical_f64};
use crate::harness::{
    FluidsError, GridChannel, GridFrame, validate_bounded_slice, validate_finite_slice,
};
use crate::pressure::{CellKind, MacGrid, PressureSolveStats};
use crate::smoke::SmokeSim;

#[derive(Debug, Clone)]
pub struct FireSim {
    pub smoke: SmokeSim,
    pub fuel: Vec<f64>,
    pub ignition_temp: f64,
    pub burn_rate: f64,
    pub heat_release: f64,
    pub soot_yield: f64,
    pub reaction_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireStepStats {
    pub fuel_consumed: f64,
    pub peak_temperature: f64,
    pub projection: PressureSolveStats,
}

impl FireSim {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        dims: [usize; 3],
        spacing: f64,
        open_top: bool,
        ambient_temperature: f64,
        ignition_temp: f64,
        burn_rate: f64,
        heat_release: f64,
        soot_yield: f64,
        buoyancy_alpha: f64,
        buoyancy_beta: f64,
        reaction_enabled: bool,
        config: &FluidsConfig,
    ) -> Result<Self, FluidsError> {
        let smoke = SmokeSim::new(
            dims,
            spacing,
            open_top,
            ambient_temperature,
            buoyancy_alpha,
            buoyancy_beta,
            true,
            config,
        )?;
        validate_physical_f64(
            "ignition_temp",
            ignition_temp,
            ambient_temperature,
            config.temperature_max,
        )?;
        validate_physical_f64("burn_rate", burn_rate, 0.0, 1e4)?;
        validate_physical_f64("heat_release", heat_release, 0.0, 1e6)?;
        validate_physical_f64("soot_yield", soot_yield, 0.0, 1e3)?;

        let n = dims[0] * dims[1] * dims[2];
        Ok(Self {
            smoke,
            fuel: vec![0.0; n],
            ignition_temp,
            burn_rate,
            heat_release,
            soot_yield,
            reaction_enabled,
        })
    }

    pub fn inject_fuel_and_heat(
        &mut self,
        center: [f64; 3],
        radius: f64,
        fuel_amount: f64,
        temp: f64,
        config: &FluidsConfig,
    ) -> Result<(), FluidsError> {
        validate_finite_slice("fire_source_center", &center)?;
        validate_physical_f64("fire_source_radius", radius, 1e-6, 100.0)?;
        config.validate_fuel(fuel_amount)?;
        config.validate_temperature(temp, self.smoke.ambient_temperature)?;

        let nx = self.smoke.grid.nx;
        let ny = self.smoke.grid.ny;
        let nz = self.smoke.grid.nz;
        let h = self.smoke.grid.spacing;
        let r2 = radius * radius;

        let mut cand_fuel = self.fuel.clone();
        let mut cand_temp = self.smoke.temperature.clone();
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
                        let c = self.smoke.grid.cell_idx(i, j, k);
                        cand_fuel[c] += fuel_amount;
                        cand_temp[c] = cand_temp[c].max(temp);
                    }
                }
            }
        }
        validate_bounded_slice("fire.fuel", &cand_fuel, 0.0, config.fuel_max)?;
        validate_bounded_slice(
            "fire.temperature",
            &cand_temp,
            self.smoke.ambient_temperature,
            config.temperature_max,
        )?;
        self.fuel = cand_fuel;
        self.smoke.temperature = cand_temp;
        Ok(())
    }

    pub fn total_fuel(&self) -> f64 {
        let dv = self.smoke.grid.spacing.powi(3);
        self.fuel.iter().map(|&f| f * dv).sum()
    }

    pub fn reaction_only_step(&mut self, dt: f64, config: &FluidsConfig) -> Result<f64, FluidsError> {
        config.validate_dt(dt)?;
        validate_bounded_slice("fire.fuel", &self.fuel, 0.0, config.fuel_max)?;
        validate_bounded_slice(
            "fire.temperature",
            &self.smoke.temperature,
            self.smoke.ambient_temperature,
            config.temperature_max,
        )?;
        validate_bounded_slice("fire.density", &self.smoke.density, 0.0, config.density_max)?;

        let n = self.fuel.len();
        let mut cand_fuel = self.fuel.clone();
        let mut cand_temp = self.smoke.temperature.clone();
        let mut cand_rho = self.smoke.density.clone();
        let mut consumed = 0.0;

        if self.reaction_enabled {
            for c in 0..n {
                let f = cand_fuel[c];
                let t = cand_temp[c];
                if f > 0.0 && t >= self.ignition_temp {
                    let d_fuel = (self.burn_rate * f * dt).min(f);
                    cand_fuel[c] = f - d_fuel;
                    cand_temp[c] = t + self.heat_release * d_fuel;
                    cand_rho[c] += self.soot_yield * d_fuel;
                    consumed += d_fuel;
                }
            }
        }

        // Fail-closed publication gate: NO clamping of out-of-band values!
        validate_bounded_slice("fire.fuel", &cand_fuel, 0.0, config.fuel_max)?;
        validate_bounded_slice(
            "fire.temperature",
            &cand_temp,
            self.smoke.ambient_temperature,
            config.temperature_max,
        )?;
        validate_bounded_slice("fire.density", &cand_rho, 0.0, config.density_max)?;

        self.fuel = cand_fuel;
        self.smoke.temperature = cand_temp;
        self.smoke.density = cand_rho;
        Ok(consumed)
    }

    pub fn step(&mut self, dt: f64, config: &FluidsConfig) -> Result<FireStepStats, FluidsError> {
        config.validate_dt(dt)?;
        validate_bounded_slice("fire.fuel", &self.fuel, 0.0, config.fuel_max)?;
        validate_bounded_slice(
            "fire.temperature",
            &self.smoke.temperature,
            self.smoke.ambient_temperature,
            config.temperature_max,
        )?;
        validate_bounded_slice("fire.density", &self.smoke.density, 0.0, config.density_max)?;

        let n = self.fuel.len();
        let mut react_fuel = self.fuel.clone();
        let mut react_temp = self.smoke.temperature.clone();
        let mut react_rho = self.smoke.density.clone();
        let mut consumed = 0.0;

        if self.reaction_enabled {
            for c in 0..n {
                let f = react_fuel[c];
                let t = react_temp[c];
                if f > 0.0 && t >= self.ignition_temp {
                    let d_fuel = (self.burn_rate * f * dt).min(f);
                    react_fuel[c] = f - d_fuel;
                    react_temp[c] = t + self.heat_release * d_fuel;
                    react_rho[c] += self.soot_yield * d_fuel;
                    consumed += d_fuel;
                }
            }
        }

        // Fail-closed before transport
        validate_bounded_slice("fire.fuel", &react_fuel, 0.0, config.fuel_max)?;
        validate_bounded_slice(
            "fire.temperature",
            &react_temp,
            self.smoke.ambient_temperature,
            config.temperature_max,
        )?;
        validate_bounded_slice("fire.density", &react_rho, 0.0, config.density_max)?;

        // Conservative upwind donor-cell advection for fuel guarantees total fuel is nonincreasing without injection
        let cand_fuel = advect_fuel_conservative(&self.smoke.grid, &react_fuel, dt, config)?;
        validate_bounded_slice("fire.fuel_advected", &cand_fuel, 0.0, config.fuel_max)?;

        let mut cand_smoke = self.smoke.clone();
        cand_smoke.temperature = react_temp;
        cand_smoke.density = react_rho;
        let projection = cand_smoke.step(dt, config)?;

        let peak_temperature = cand_smoke
            .temperature
            .iter()
            .copied()
            .fold(cand_smoke.ambient_temperature, f64::max);

        self.smoke = cand_smoke;
        self.fuel = cand_fuel;

        Ok(FireStepStats {
            fuel_consumed: consumed,
            peak_temperature,
            projection,
        })
    }

    pub fn to_fuel_frame(&self, config: &FluidsConfig) -> Result<GridFrame, FluidsError> {
        GridFrame::new(
            [self.smoke.grid.nx, self.smoke.grid.ny, self.smoke.grid.nz],
            self.smoke.grid.spacing,
            self.smoke.time,
            GridChannel::Fuel,
            self.fuel.clone(),
            config,
        )
    }
}

fn advect_fuel_conservative(
    grid: &MacGrid,
    fuel: &[f64],
    dt: f64,
    config: &FluidsConfig,
) -> Result<Vec<f64>, FluidsError> {
    let nx = grid.nx;
    let ny = grid.ny;
    let nz = grid.nz;
    let h = grid.spacing;

    let max_u = grid
        .u
        .iter()
        .chain(grid.v.iter())
        .chain(grid.w.iter())
        .map(|v| v.abs())
        .fold(0.0f64, f64::max);
    let cfl_sub = ((max_u * dt / h * 2.0).ceil() as usize).max(1);
    if cfl_sub > config.max_substeps {
        return Err(FluidsError::resource_limit(format!(
            "fire fuel advection substeps={cfl_sub} exceeds max_substeps={}",
            config.max_substeps
        )));
    }
    let sub_dt = dt / (cfl_sub as f64);
    let alpha = sub_dt / h;

    let mut cur = fuel.to_vec();
    let mut next = cur.clone();
    for _ in 0..cfl_sub {
        next.copy_from_slice(&cur);
        for k in 0..nz {
            for j in 0..ny {
                for i in 1..nx {
                    let c_l = (i - 1) + nx * (j + ny * k);
                    let c_r = i + nx * (j + ny * k);
                    if grid.cells[c_l] == CellKind::Solid || grid.cells[c_r] == CellKind::Solid {
                        continue;
                    }
                    let u = grid.u[grid.u_idx(i, j, k)];
                    let flux = alpha * u * if u >= 0.0 { cur[c_l] } else { cur[c_r] };
                    next[c_l] -= flux;
                    next[c_r] += flux;
                }
            }
        }
        for k in 0..nz {
            for j in 1..=ny {
                for i in 0..nx {
                    let c_b = i + nx * ((j - 1) + ny * k);
                    if j < ny {
                        let c_t = i + nx * (j + ny * k);
                        if grid.cells[c_b] == CellKind::Solid || grid.cells[c_t] == CellKind::Solid
                        {
                            continue;
                        }
                        let v = grid.v[grid.v_idx(i, j, k)];
                        let flux = alpha * v * if v >= 0.0 { cur[c_b] } else { cur[c_t] };
                        next[c_b] -= flux;
                        next[c_t] += flux;
                    } else if grid.open_top && grid.cells[c_b] != CellKind::Solid {
                        let v_top = grid.v[grid.v_idx(i, ny, k)];
                        if v_top > 0.0 {
                            next[c_b] -= alpha * v_top * cur[c_b];
                        }
                    }
                }
            }
        }
        for k in 1..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let c_f = i + nx * (j + ny * (k - 1));
                    let c_b = i + nx * (j + ny * k);
                    if grid.cells[c_f] == CellKind::Solid || grid.cells[c_b] == CellKind::Solid {
                        continue;
                    }
                    let w = grid.w[grid.w_idx(i, j, k)];
                    let flux = alpha * w * if w >= 0.0 { cur[c_f] } else { cur[c_b] };
                    next[c_f] -= flux;
                    next[c_b] += flux;
                }
            }
        }
        for v in &mut next {
            if *v < 0.0 && *v > -1e-14 {
                *v = 0.0;
            }
        }
        std::mem::swap(&mut cur, &mut next);
    }
    Ok(cur)
}
