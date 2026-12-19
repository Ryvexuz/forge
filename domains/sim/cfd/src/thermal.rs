//! Passive scalar / thermal advection-diffusion on the [`TurbulentFlow`] MAC grid (GAP15-01).
//!
//! The temperature `T` lives at the `nx x ny` cell centers and is advanced explicitly in
//! finite-volume conservation form with the flow's current face velocities:
//!
//! * advection: first-order upwind with the face-normal velocities `u` and `v`;
//! * diffusion: `alpha_eff = alpha + nu_t / Pr_t` per cell, harmonic mean on interior faces;
//! * open boundaries: the inflow face carries `rho c_p u T_in`, the outflow face
//!   `rho c_p u T` (zero gradient); neither carries a diffusive flux;
//! * walls (domain walls and obstacle faces): a [`ThermalWallBc`] evaluated half a cell
//!   from the fluid cell center (`y_p = h / 2`) with the fluid-side conductance
//!   `h_cell = k_eff / y_p`, `k_eff = rho c_p alpha_eff`. With
//!   [`ThermalConfig::use_wall_function`] and a [`WallTreatment::LaunderSpalding`] flow,
//!   `h_cell = rho c_p u_tau_k / T+` from the Jayatilleke thermal law of the wall
//!   ([`ThermalWallLaw`]).
//!
//! One face-flux routine serves [`ThermalScalar::step`],
//! [`ThermalScalar::wall_heat_diagnostics`] and [`ThermalScalar::global_energy_balance`],
//! so the reported boundary heat equals the energy change of a step. The explicit step
//! requires `dt * max_rate <= 0.8`, where `max_rate` bounds the diagonal coefficient of
//! every cell; with a discretely divergence-free velocity the update is then a convex
//! combination of neighbor, wall and inflow temperatures (discrete maximum principle).
//!
//! Signs: `q_into_fluid_w_m2 > 0` heats the fluid and `q_into_solid_w_m2 = -q_into_fluid`,
//! the convention of `multiphysics::WallHeatFlux`.

use crate::solver::CfdError;
use crate::turbulent::TurbulentFlow;
use crate::wall::{WallFunctionParams, WallTreatment};

/// Thermal condition of one wall group.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ThermalWallBc {
    /// Zero heat flux.
    #[default]
    Adiabatic,
    /// Prescribed wall temperature (K).
    FixedTemperature(f64),
    /// Prescribed heat flux into the fluid (W/m^2).
    FixedHeatFlux { q_into_fluid_w_m2: f64 },
    /// Robin condition: an external film `h` to `ambient_k` in series with the fluid side.
    Convective { h_w_m2_k: f64, ambient_k: f64 },
}

impl ThermalWallBc {
    fn validate(&self) -> Result<(), CfdError> {
        let ok = match *self {
            Self::Adiabatic => true,
            Self::FixedTemperature(t) => t.is_finite(),
            Self::FixedHeatFlux { q_into_fluid_w_m2 } => q_into_fluid_w_m2.is_finite(),
            Self::Convective {
                h_w_m2_k,
                ambient_k,
            } => h_w_m2_k.is_finite() && h_w_m2_k >= 0.0 && ambient_k.is_finite(),
        };
        if ok {
            Ok(())
        } else {
            Err(CfdError::InvalidPhysics(
                "thermal wall values must be finite with h >= 0",
            ))
        }
    }
}

/// Thermal boundary set. `left`/`right` apply to closed side walls only.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ThermalBoundary {
    pub bottom: ThermalWallBc,
    pub top: ThermalWallBc,
    pub left: ThermalWallBc,
    pub right: ThermalWallBc,
    pub obstacle: ThermalWallBc,
    /// Inflow temperature per cell row for an open x boundary (`ny` values). `None` uses
    /// [`ThermalConfig::initial_t`].
    pub inflow_t: Option<Vec<f64>>,
}

impl ThermalBoundary {
    fn validate(&self, ny: usize) -> Result<(), CfdError> {
        for bc in [self.bottom, self.top, self.left, self.right, self.obstacle] {
            bc.validate()?;
        }
        if let Some(t) = &self.inflow_t
            && (t.len() != ny || t.iter().any(|x| !x.is_finite()))
        {
            return Err(CfdError::InvalidPhysics(
                "inflow temperature must have ny finite values",
            ));
        }
        Ok(())
    }
}

/// Problem definition for [`ThermalScalar::new`].
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalConfig {
    /// Molecular thermal diffusivity `alpha` (m^2/s).
    pub diffusivity: f64,
    /// Turbulent Prandtl number (typically 0.85).
    pub pr_t: f64,
    /// Volumetric heat capacity `rho c_p` (J/(m^3 K)).
    pub rho_cp: f64,
    /// Initial temperature of every cell (K).
    pub initial_t: f64,
    pub boundary: ThermalBoundary,
    /// Uniform volumetric heat source in the fluid (W/m^3).
    pub source_w_m3: f64,
    /// Use the Jayatilleke thermal wall function when the flow uses Launder–Spalding.
    pub use_wall_function: bool,
}

impl ThermalConfig {
    /// `alpha = nu / pr`, `Pr_t = 0.85`, `rho c_p = 1`, no source, no wall function.
    pub fn from_prandtl(
        nu: f64,
        pr: f64,
        initial_t: f64,
        boundary: ThermalBoundary,
    ) -> Result<Self, CfdError> {
        if [nu, pr].iter().any(|x| !x.is_finite() || *x <= 0.0) {
            return Err(CfdError::InvalidPhysics(
                "nu and Pr must be positive finite",
            ));
        }
        Ok(Self {
            diffusivity: nu / pr,
            pr_t: 0.85,
            rho_cp: 1.0,
            initial_t,
            boundary,
            source_w_m3: 0.0,
            use_wall_function: false,
        })
    }

    fn validate(&self, ny: usize) -> Result<(), CfdError> {
        if [self.diffusivity, self.pr_t, self.rho_cp]
            .iter()
            .any(|x| !x.is_finite() || *x <= 0.0)
            || !self.initial_t.is_finite()
            || !self.source_w_m3.is_finite()
        {
            return Err(CfdError::InvalidPhysics(
                "diffusivity, Pr_t and rho c_p must be positive finite; T0 and source finite",
            ));
        }
        self.boundary.validate(ny)
    }
}

/// Jayatilleke thermal law of the wall `T+ = Pr_t (u+ + P)` with a linear sublayer
/// `T+ = Pr y+`. The switch `y_plus_t_crit` is the larger crossing of the two branches,
/// so `T+` is continuous and increasing in `y+`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermalWallLaw {
    pub params: WallFunctionParams,
    pub pr: f64,
    pub pr_t: f64,
    /// `P = 9.24 ((Pr/Pr_t)^(3/4) - 1) (1 + 0.28 exp(-0.007 Pr/Pr_t))`.
    pub p: f64,
    pub y_plus_t_crit: f64,
}

impl ThermalWallLaw {
    pub fn new(params: WallFunctionParams, pr: f64, pr_t: f64) -> Result<Self, CfdError> {
        params.validate()?;
        if [pr, pr_t].iter().any(|x| !x.is_finite() || *x <= 0.0) {
            return Err(CfdError::InvalidPhysics(
                "Pr and Pr_t must be positive finite",
            ));
        }
        let r = pr / pr_t;
        let p = 9.24 * (r.powf(0.75) - 1.0) * (1.0 + 0.28 * (-0.007 * r).exp());
        let (kappa, e) = (params.kappa, params.e_wall);
        // g is convex with its minimum at pr_t / (kappa pr); Newton from the right of the
        // larger root converges monotonically.
        let g = |y: f64| pr * y - pr_t * ((e * y).ln() / kappa + p);
        let y_min = pr_t / (kappa * pr);
        if g(y_min) >= 0.0 {
            return Err(CfdError::InvalidPhysics(
                "thermal sublayer does not meet the log law",
            ));
        }
        let mut y = 2.0 * y_min;
        while g(y) < 0.0 {
            y *= 2.0;
        }
        for _ in 0..100 {
            let step = g(y) / (pr - pr_t / (kappa * y));
            y -= step;
            if step.abs() <= 1e-15 * y {
                break;
            }
        }
        Ok(Self {
            params,
            pr,
            pr_t,
            p,
            y_plus_t_crit: y,
        })
    }

    /// Dimensionless temperature `T+` at `y+ >= 0`.
    #[must_use]
    pub fn t_plus(&self, y_plus: f64) -> f64 {
        if y_plus <= self.y_plus_t_crit {
            self.pr * y_plus
        } else {
            let u_plus = (self.params.e_wall * y_plus).ln() / self.params.kappa;
            self.pr_t * (u_plus + self.p)
        }
    }
}

/// One wall face of a fluid cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallHeatSample {
    /// Wall face center.
    pub x: f64,
    pub y: f64,
    /// Unit wall normal pointing into the fluid.
    pub normal: [f64; 2],
    /// Face length per unit depth.
    pub length: f64,
    /// Fluid cell `(i, j)` next to the face.
    pub cell: (usize, usize),
    /// Distance from the cell center to the wall.
    pub y_p: f64,
    pub t_cell_k: f64,
    pub t_wall_k: f64,
    pub q_into_fluid_w_m2: f64,
    /// `-q_into_fluid_w_m2`.
    pub q_into_solid_w_m2: f64,
    /// Effective conductance between the cell and the driving temperature.
    pub h_eff_w_m2_k: f64,
}

impl WallHeatSample {
    /// `Nu = q l_ref / (k_fluid (T_wall - t_ref))`.
    pub fn nusselt(&self, l_ref: f64, k_fluid: f64, t_ref: f64) -> Result<f64, CfdError> {
        let dt = self.t_wall_k - t_ref;
        if [l_ref, k_fluid].iter().any(|x| !x.is_finite() || *x <= 0.0)
            || !dt.is_finite()
            || dt == 0.0
        {
            return Err(CfdError::InvalidPhysics(
                "Nusselt needs positive l_ref and k and T_wall != t_ref",
            ));
        }
        Ok(self.q_into_fluid_w_m2 * l_ref / (k_fluid * dt))
    }
}

/// Wall heat summary of a [`ThermalScalar`] state. Totals are W per unit depth.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalWallDiagnostics {
    pub samples: Vec<WallHeatSample>,
    pub total_heat_into_fluid_w: f64,
    pub total_heat_into_solid_w: f64,
    /// Fluid-cell temperature extremes and mean.
    pub min_t_k: f64,
    pub max_t_k: f64,
    pub mean_t_k: f64,
    /// Flow-weighted temperature on the outflow faces (open x boundary only).
    pub bulk_outflow_t_k: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FaceKind {
    Interior,
    Wall(ThermalWallBc),
    Inlet,
    Outlet,
}

/// Evaluated face of a fluid cell.
#[derive(Debug, Clone, Copy)]
struct FaceFlux {
    kind: FaceKind,
    /// Heat flux density into the cell (W/m^2).
    q_in: f64,
    /// Bound on this face's contribution to the cell's diagonal rate (1/s).
    rate: f64,
    /// `(T_wall, h_eff)` of a wall face.
    wall: (f64, f64),
}

/// `(di, dj)` of the east, west, north and south faces.
const DIRS: [(isize, isize); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];

/// Explicit cell-centered thermal scalar on a [`TurbulentFlow`] grid.
#[derive(Debug, Clone)]
pub struct ThermalScalar {
    config: ThermalConfig,
    nx: usize,
    ny: usize,
    nu: f64,
    law: Option<ThermalWallLaw>,
    t: Vec<f64>,
}

impl ThermalScalar {
    pub fn new(flow: &TurbulentFlow, config: ThermalConfig) -> Result<Self, CfdError> {
        let (nx, ny) = (flow.nx(), flow.ny());
        if nx < 4 || ny < 4 {
            return Err(CfdError::InvalidGrid);
        }
        config.validate(ny)?;
        let nu = flow.molecular_nu();
        let law = match (config.use_wall_function, flow.wall_treatment()) {
            (true, WallTreatment::LaunderSpalding(_)) => {
                let params = flow
                    .wall_function_params()
                    .ok_or(CfdError::InvalidPhysics("wall function parameters missing"))?;
                Some(ThermalWallLaw::new(
                    params,
                    nu / config.diffusivity,
                    config.pr_t,
                )?)
            }
            _ => None,
        };
        Ok(Self {
            t: vec![config.initial_t; nx * ny],
            config,
            nx,
            ny,
            nu,
            law,
        })
    }

    /// Cell-center temperature, row-major `nx x ny` (solid cells keep `initial_t`).
    #[must_use]
    pub fn temperature(&self) -> &[f64] {
        &self.t
    }

    #[must_use]
    pub fn config(&self) -> &ThermalConfig {
        &self.config
    }

    /// Active thermal wall law, if the wall function is in use.
    #[must_use]
    pub fn wall_law(&self) -> Option<&ThermalWallLaw> {
        self.law.as_ref()
    }

    /// Replace the boundary set without reallocating the field. On error nothing changes.
    pub fn set_boundary(&mut self, boundary: ThermalBoundary) -> Result<(), CfdError> {
        boundary.validate(self.ny)?;
        self.config.boundary = boundary;
        Ok(())
    }

    fn check_flow(&self, flow: &TurbulentFlow) -> Result<(), CfdError> {
        if flow.nx() == self.nx && flow.ny() == self.ny {
            Ok(())
        } else {
            Err(CfdError::InvalidGrid)
        }
    }

    fn alpha_eff(&self, flow: &TurbulentFlow, c: usize) -> f64 {
        self.config.diffusivity + flow.nu_t()[c] / self.config.pr_t
    }

    /// Fluid-side wall conductance `h_cell` (W/(m^2 K)) of cell `c` at distance `y_p`.
    fn wall_conductance(&self, flow: &TurbulentFlow, c: usize, y_p: f64) -> f64 {
        let rho_cp = self.config.rho_cp;
        let Some(law) = &self.law else {
            return rho_cp * self.alpha_eff(flow, c) / y_p;
        };
        let u_tau_k = law.params.c_mu.sqrt().sqrt() * flow.k()[c].max(0.0).sqrt();
        let y_plus = u_tau_k * y_p / self.nu;
        if y_plus > law.y_plus_t_crit {
            rho_cp * u_tau_k / law.t_plus(y_plus)
        } else {
            rho_cp * self.config.diffusivity / y_p
        }
    }

    /// The four faces of fluid cell `(i, j)` for temperature field `t`.
    fn faces(&self, flow: &TurbulentFlow, t: &[f64], i: usize, j: usize) -> [FaceFlux; 4] {
        let (nx, ny) = (self.nx, self.ny);
        let (dx, dy) = (flow.dx(), flow.dy());
        let (u, v) = (flow.u(), flow.v());
        let c = j * nx + i;
        let tc = t[c];
        let rho_cp = self.config.rho_cp;
        let b = &self.config.boundary;
        let periodic = flow.x_periodic();
        let open = flow.x_open();
        DIRS.map(|(di, dj)| {
            let h = if di != 0 { dx } else { dy };
            // Outward face-normal velocity.
            let un = match (di, dj) {
                (1, _) => u[j * (nx + 1) + if periodic { (i + 1) % nx } else { i + 1 }],
                (-1, _) => -u[j * (nx + 1) + i],
                (_, 1) => v[(j + 1) * nx + i],
                _ => -v[j * nx + i],
            };
            let (ni, nj) = (i as isize + di, j as isize + dj);
            let wall_bc = if nj < 0 {
                Some(b.bottom)
            } else if nj >= ny as isize {
                Some(b.top)
            } else if (ni < 0 || ni >= nx as isize) && !periodic {
                if open {
                    None
                } else if ni < 0 {
                    Some(b.left)
                } else {
                    Some(b.right)
                }
            } else {
                let ni = ni.rem_euclid(nx as isize) as usize;
                flow.is_solid(ni, nj as usize).then_some(b.obstacle)
            };
            if let Some(bc) = wall_bc {
                let h_cell = self.wall_conductance(flow, c, 0.5 * h);
                let (t_wall, q, h_eff, diag) = wall_eval(bc, tc, h_cell);
                return FaceFlux {
                    kind: FaceKind::Wall(bc),
                    q_in: q,
                    rate: diag / (rho_cp * h),
                    wall: (t_wall, h_eff),
                };
            }
            // Open boundary (periodic wraps are handled as interior faces below).
            if (ni < 0 || ni >= nx as isize) && !periodic {
                let inlet = ni < 0;
                let t_in = if inlet && un < 0.0 {
                    b.inflow_t
                        .as_ref()
                        .map_or(self.config.initial_t, |row| row[j])
                } else {
                    tc
                };
                return FaceFlux {
                    kind: if inlet {
                        FaceKind::Inlet
                    } else {
                        FaceKind::Outlet
                    },
                    q_in: -rho_cp * un * t_in,
                    rate: un.abs() / h,
                    wall: (0.0, 0.0),
                };
            }
            let n = nj as usize * nx + ni.rem_euclid(nx as isize) as usize;
            let (ac, an) = (self.alpha_eff(flow, c), self.alpha_eff(flow, n));
            let d = 2.0 * ac * an / (ac + an);
            let t_up = if un > 0.0 { tc } else { t[n] };
            FaceFlux {
                kind: FaceKind::Interior,
                q_in: rho_cp * d * (t[n] - tc) / h - rho_cp * un * t_up,
                rate: d / (h * h) + un.abs() / h,
                wall: (0.0, 0.0),
            }
        })
    }

    fn fluid_cells<'a>(
        &self,
        flow: &'a TurbulentFlow,
    ) -> impl Iterator<Item = (usize, usize)> + 'a {
        let (nx, ny) = (self.nx, self.ny);
        (0..ny)
            .flat_map(move |j| (0..nx).map(move |i| (i, j)))
            .filter(|&(i, j)| !flow.is_solid(i, j))
    }

    fn max_rate(&self, flow: &TurbulentFlow) -> f64 {
        self.fluid_cells(flow)
            .map(|(i, j)| self.faces(flow, &self.t, i, j).iter().map(|f| f.rate).sum())
            .fold(0.0, f64::max)
    }

    /// Largest time step accepted by [`Self::step`] (`0` for a mismatched flow grid).
    #[must_use]
    pub fn max_stable_dt(&self, flow: &TurbulentFlow) -> f64 {
        if self.check_flow(flow).is_err() {
            return 0.0;
        }
        let rate = self.max_rate(flow);
        if rate > 0.0 {
            0.8 / rate
        } else {
            f64::INFINITY
        }
    }

    /// Advance one explicit step on the flow's current velocity and eddy viscosity and
    /// return the largest fluid-cell `|dT/dt|`. On error the temperature is unchanged.
    pub fn step(&mut self, flow: &TurbulentFlow, dt: f64) -> Result<f64, CfdError> {
        self.check_flow(flow)?;
        let rate = self.max_rate(flow);
        if !dt.is_finite() || dt <= 0.0 || dt * rate > 0.8 * (1.0 + 1e-12) {
            return Err(CfdError::UnstableCfl);
        }
        let (dx, dy) = (flow.dx(), flow.dy());
        let rho_cp = self.config.rho_cp;
        let mut t_new = self.t.clone();
        let mut max_rate = 0.0_f64;
        for (i, j) in self.fluid_cells(flow) {
            let c = j * self.nx + i;
            let faces = self.faces(flow, &self.t, i, j);
            let mut dtdt = self.config.source_w_m3 / rho_cp;
            for (f, (di, _)) in faces.iter().zip(DIRS) {
                dtdt += f.q_in / (rho_cp * if di != 0 { dx } else { dy });
            }
            t_new[c] = self.t[c] + dt * dtdt;
            if !t_new[c].is_finite() {
                return Err(CfdError::InvalidPhysics("non-finite temperature"));
            }
            max_rate = max_rate.max(dtdt.abs());
        }
        self.t = t_new;
        Ok(max_rate)
    }

    /// Pseudo-time march at `0.99 * max_stable_dt` until `|dT/dt| <= rate_tol` or
    /// `max_iters` steps. Returns `(steps taken, last rate)`; compare the rate with
    /// `rate_tol` to detect non-convergence.
    pub fn solve_steady(
        &mut self,
        flow: &TurbulentFlow,
        max_iters: usize,
        rate_tol: f64,
    ) -> Result<(usize, f64), CfdError> {
        self.check_flow(flow)?;
        if max_iters == 0 || !rate_tol.is_finite() || rate_tol < 0.0 {
            return Err(CfdError::InvalidPhysics(
                "steady solve needs max_iters > 0 and finite rate_tol >= 0",
            ));
        }
        let dt = self.max_stable_dt(flow);
        let dt = if dt.is_finite() { 0.99 * dt } else { 1.0 };
        let mut rate = f64::INFINITY;
        for it in 1..=max_iters {
            rate = self.step(flow, dt)?;
            if rate <= rate_tol {
                return Ok((it, rate));
            }
        }
        Ok((max_iters, rate))
    }

    /// Heat flux at every wall face of a fluid cell, from the same face fluxes as `step`.
    #[must_use]
    pub fn wall_heat_diagnostics(&self, flow: &TurbulentFlow) -> ThermalWallDiagnostics {
        let mut samples = Vec::new();
        let (mut min_t, mut max_t, mut sum_t, mut n) = (f64::INFINITY, f64::NEG_INFINITY, 0.0, 0);
        let (mut out_q, mut out_qt) = (0.0, 0.0);
        if self.check_flow(flow).is_ok() {
            let (dx, dy) = (flow.dx(), flow.dy());
            for (i, j) in self.fluid_cells(flow) {
                let tc = self.t[j * self.nx + i];
                min_t = min_t.min(tc);
                max_t = max_t.max(tc);
                sum_t += tc;
                n += 1;
                let (xc, yc) = ((i as f64 + 0.5) * dx, (j as f64 + 0.5) * dy);
                for (f, (di, dj)) in self.faces(flow, &self.t, i, j).iter().zip(DIRS) {
                    let (h, length) = if di != 0 { (dx, dy) } else { (dy, dx) };
                    match f.kind {
                        FaceKind::Wall(_) => samples.push(WallHeatSample {
                            x: xc + 0.5 * dx * di as f64,
                            y: yc + 0.5 * dy * dj as f64,
                            normal: [-di as f64, -dj as f64],
                            length,
                            cell: (i, j),
                            y_p: 0.5 * h,
                            t_cell_k: tc,
                            t_wall_k: f.wall.0,
                            q_into_fluid_w_m2: f.q_in,
                            q_into_solid_w_m2: -f.q_in,
                            h_eff_w_m2_k: f.wall.1,
                        }),
                        FaceKind::Outlet => {
                            let un = flow.u()[j * (self.nx + 1) + self.nx];
                            out_q += un * length;
                            out_qt += un * tc * length;
                        }
                        FaceKind::Interior | FaceKind::Inlet => {}
                    }
                }
            }
        }
        let total: f64 = samples.iter().map(|s| s.q_into_fluid_w_m2 * s.length).sum();
        let none = n == 0;
        ThermalWallDiagnostics {
            samples,
            total_heat_into_fluid_w: total,
            total_heat_into_solid_w: -total,
            min_t_k: if none { 0.0 } else { min_t },
            max_t_k: if none { 0.0 } else { max_t },
            mean_t_k: if none { 0.0 } else { sum_t / n as f64 },
            bulk_outflow_t_k: (out_q > 0.0).then(|| out_qt / out_q),
        }
    }

    /// Net heat input into the fluid (W per unit depth): wall heat, inflow minus outflow
    /// enthalpy and the volumetric source. It equals `d/dt sum(rho c_p T V)` of the next
    /// step and vanishes at steady state. `NaN` for a mismatched flow grid.
    #[must_use]
    pub fn global_energy_balance(&self, flow: &TurbulentFlow) -> f64 {
        if self.check_flow(flow).is_err() {
            return f64::NAN;
        }
        let (dx, dy) = (flow.dx(), flow.dy());
        let mut total = 0.0;
        for (i, j) in self.fluid_cells(flow) {
            total += self.config.source_w_m3 * dx * dy;
            for (f, (di, _)) in self.faces(flow, &self.t, i, j).iter().zip(DIRS) {
                if f.kind != FaceKind::Interior {
                    total += f.q_in * if di != 0 { dy } else { dx };
                }
            }
        }
        total
    }
}

/// `(T_wall, q_into_fluid, h_eff, diagonal conductance)` of a wall face with fluid-side
/// conductance `h_cell` and cell temperature `tc`.
fn wall_eval(bc: ThermalWallBc, tc: f64, h_cell: f64) -> (f64, f64, f64, f64) {
    match bc {
        ThermalWallBc::Adiabatic => (tc, 0.0, h_cell, 0.0),
        ThermalWallBc::FixedTemperature(tw) => (tw, h_cell * (tw - tc), h_cell, h_cell),
        ThermalWallBc::FixedHeatFlux { q_into_fluid_w_m2 } => (
            tc + q_into_fluid_w_m2 / h_cell,
            q_into_fluid_w_m2,
            h_cell,
            0.0,
        ),
        ThermalWallBc::Convective {
            h_w_m2_k,
            ambient_k,
        } => {
            if h_w_m2_k == 0.0 {
                return (tc, 0.0, 0.0, 0.0);
            }
            let h_eff = h_w_m2_k * h_cell / (h_w_m2_k + h_cell);
            let q = h_eff * (ambient_k - tc);
            (tc + q / h_cell, q, h_eff, h_eff)
        }
    }
}
