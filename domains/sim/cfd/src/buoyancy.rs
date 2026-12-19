//! Boussinesq natural-convection coupling for [`TurbulentFlow`] and [`ThermalScalar`] (GAP18-06).
//!
//! Gravity acts along `-y` with magnitude `gravity_m_s2`, producing a vertical buoyancy
//! acceleration
//!
//! ```text
//! f_y(i, j) = g * beta * (0.5 * (T(i, j - 1) + T(i, j)) - T_ref)
//! ```
//!
//! on every active interior MAC `v`-face `(i, j)`. Fluid warmer than `t_ref_k` experiences
//! an upward (`+y`) acceleration and cooler fluid experiences a downward (`-y`) acceleration,
//! driving clockwise circulation in a left-hot / right-cold cavity.

use crate::solver::CfdError;
use crate::thermal::{ThermalScalar, ThermalWallBc};
use crate::turbulent::{FlowStepFields, TurbulentFlow};

/// Restores displaced [`TurbulentFlow`] fields on drop unless [`Self::commit`] is called.
struct FlowRollbackGuard<'a> {
    flow: &'a mut TurbulentFlow,
    previous: Option<FlowStepFields>,
}

impl FlowRollbackGuard<'_> {
    fn commit(mut self) {
        self.previous = None;
    }
}

impl Drop for FlowRollbackGuard<'_> {
    fn drop(&mut self) {
        if let Some(mut previous) = self.previous.take() {
            self.flow.swap_step_fields(&mut previous);
        }
    }
}

/// Standard terrestrial gravitational acceleration (`m/s^2`).
const STANDARD_GRAVITY_M_S2: f64 = 9.81;

/// Boussinesq thermal-buoyancy parameters.
///
/// Gravity points in `-y`, so `f_y = g * beta * (T - T_ref)` points in `+y` for `T > T_ref`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoussinesqConfig {
    /// Downward gravitational acceleration magnitude `g` (`m/s^2`, positive finite).
    pub gravity_m_s2: f64,
    /// Volumetric thermal expansion coefficient `beta` (`1/K`, positive finite).
    pub beta_per_k: f64,
    /// Reference temperature `T_ref` (`K`, finite).
    pub t_ref_k: f64,
}

impl BoussinesqConfig {
    /// Validate that `gravity_m_s2` and `beta_per_k` are positive finite and `t_ref_k` is finite.
    pub fn validate(&self) -> Result<(), CfdError> {
        if !self.gravity_m_s2.is_finite()
            || self.gravity_m_s2 <= 0.0
            || !self.beta_per_k.is_finite()
            || self.beta_per_k <= 0.0
            || !self.t_ref_k.is_finite()
            || !(self.gravity_m_s2 * self.beta_per_k).is_finite()
        {
            return Err(CfdError::InvalidPhysics(
                "Boussinesq gravity and beta must be positive finite and T_ref finite",
            ));
        }
        Ok(())
    }

    /// Construct `(config, alpha_thermal)` matching a target Rayleigh number
    /// `Ra = g * beta * delta_t * length^3 / (nu * alpha)` and Prandtl number `Pr = nu / alpha`.
    ///
    /// Uses `gravity_m_s2 = 9.81` and computes `beta_per_k` so `g * beta` is exact.
    pub fn from_rayleigh(
        ra: f64,
        pr: f64,
        nu: f64,
        length: f64,
        delta_t: f64,
        t_ref_k: f64,
    ) -> Result<(Self, f64), CfdError> {
        if [ra, pr, nu, length, delta_t]
            .iter()
            .any(|x| !x.is_finite() || *x <= 0.0)
            || !t_ref_k.is_finite()
        {
            return Err(CfdError::InvalidPhysics(
                "Ra, Pr, nu, length, and delta_t must be positive finite; t_ref_k finite",
            ));
        }
        let alpha = nu / pr;
        let denom = STANDARD_GRAVITY_M_S2 * delta_t * length.powi(3);
        let beta_per_k = (ra * nu * alpha) / denom;
        if !alpha.is_finite() || alpha <= 0.0 || !beta_per_k.is_finite() || beta_per_k <= 0.0 {
            return Err(CfdError::InvalidPhysics(
                "derived thermal diffusivity and expansion coefficient must be positive finite",
            ));
        }
        let config = Self {
            gravity_m_s2: STANDARD_GRAVITY_M_S2,
            beta_per_k,
            t_ref_k,
        };
        config.validate()?;
        Ok((config, alpha))
    }
}

/// Coupled incompressible Boussinesq natural-convection state.
#[derive(Debug)]
pub struct BuoyantFlow {
    pub flow: TurbulentFlow,
    pub thermal: ThermalScalar,
    pub buoyancy: BoussinesqConfig,
}

impl BuoyantFlow {
    /// Pair a [`TurbulentFlow`] and [`ThermalScalar`] with a [`BoussinesqConfig`].
    ///
    /// Validates `buoyancy`, verifies that `flow` and `thermal` share the same `(nx, ny)` grid
    /// dimensions and compatible wall-function settings, and checks that all temperatures are
    /// finite.
    pub fn new(
        flow: TurbulentFlow,
        thermal: ThermalScalar,
        buoyancy: BoussinesqConfig,
    ) -> Result<Self, CfdError> {
        buoyancy.validate()?;
        let cells = flow
            .nx()
            .checked_mul(flow.ny())
            .ok_or(CfdError::InvalidGrid)?;
        if thermal.temperature().len() != cells
            || thermal.max_stable_dt(&flow) <= 0.0
            || thermal.global_energy_balance(&flow).is_nan()
        {
            return Err(CfdError::InvalidGrid);
        }
        if thermal.temperature().iter().any(|t| !t.is_finite()) {
            return Err(CfdError::InvalidPhysics("thermal field must be finite"));
        }
        if let Some(law) = thermal.wall_law() {
            let expected_pr = flow.molecular_nu() / thermal.config().diffusivity;
            let params_match = flow.wall_function_params().is_some_and(|p| p == law.params);
            if !params_match || (law.pr - expected_pr).abs() > 1e-12 * expected_pr.max(1.0) {
                return Err(CfdError::InvalidPhysics(
                    "thermal wall law does not match flow wall treatment or viscosity",
                ));
            }
        }
        Ok(Self {
            flow,
            thermal,
            buoyancy,
        })
    }

    /// Face-averaged Boussinesq vertical acceleration (`m/s^2`) on the `nx x (ny + 1)` MAC
    /// `v`-face grid. Inactive, boundary, and solid-adjacent faces are zero.
    fn compute_v_body_force(&self) -> Vec<f64> {
        let (nx, ny) = (self.flow.nx(), self.flow.ny());
        let t = self.thermal.temperature();
        let gb = self.buoyancy.gravity_m_s2 * self.buoyancy.beta_per_k;
        let t_ref = self.buoyancy.t_ref_k;
        let mut v_force = vec![0.0; nx * (ny + 1)];
        for j in 1..ny {
            for i in 0..nx {
                if !self.flow.v_face_blocked(i, j) {
                    let t_south = t[(j - 1) * nx + i];
                    let t_north = t[j * nx + i];
                    let dt_face = 0.5 * ((t_south - t_ref) + (t_north - t_ref));
                    v_force[j * nx + i] = gb * dt_face;
                }
            }
        }
        v_force
    }

    /// Largest explicit time step satisfying the momentum, thermal, and buoyancy-coupled
    /// stability limits (`0.0` if the flow and thermal grids do not match or buoyancy is invalid).
    #[must_use]
    pub fn max_stable_dt(&self) -> f64 {
        if self.buoyancy.validate().is_err() {
            return 0.0;
        }
        let dt_flow = self.flow.max_stable_dt();
        let dt_thermal = self.thermal.max_stable_dt(&self.flow);
        if dt_flow <= 0.0 || dt_thermal <= 0.0 {
            return 0.0;
        }
        let a_max = self
            .compute_v_body_force()
            .into_iter()
            .fold(0.0_f64, |m, f| m.max(f.abs()));
        let dt_coupled = if a_max > 0.0 {
            let h_min = self.flow.dx().min(self.flow.dy());
            let rate_t = if dt_thermal.is_finite() {
                0.8 / dt_thermal
            } else {
                0.0
            };
            let coeff = 2.0 * a_max / h_min;
            (2.0 * 0.8) / (rate_t + (rate_t * rate_t + 4.0 * 0.8 * coeff).sqrt())
        } else {
            dt_thermal
        };
        dt_flow.min(dt_thermal).min(dt_coupled)
    }

    /// Advance one explicit coupled Boussinesq step and return the maximum absolute fluid-cell
    /// velocity divergence after projection.
    ///
    /// Atomic on error: if either the flow or thermal update fails (including when post-flow
    /// velocities, eddy viscosity, or wall-law `k` tighten the thermal stability limit), both
    /// `self.flow` and `self.thermal` are left bit-for-bit unchanged.
    pub fn step(&mut self, dt: f64) -> Result<f64, CfdError> {
        self.buoyancy.validate()?;
        if !dt.is_finite() || dt <= 0.0 {
            return Err(CfdError::UnstableCfl);
        }
        let dt_thermal = self.thermal.max_stable_dt(&self.flow);
        if dt_thermal <= 0.0 {
            return Err(CfdError::InvalidGrid);
        }
        if dt > dt_thermal * (1.0 + 1e-12) {
            return Err(CfdError::UnstableCfl);
        }
        let v_force = self.compute_v_body_force();
        let (mut staged_flow, max_div) = self
            .flow
            .compute_step_with_v_body_force(dt, Some(&v_force))?;
        self.flow.swap_step_fields(&mut staged_flow);
        let guard = FlowRollbackGuard {
            flow: &mut self.flow,
            previous: Some(staged_flow),
        };
        self.thermal.step(guard.flow, dt)?;
        guard.commit();
        Ok(max_div)
    }

    /// Mean wall Nusselt numbers `(nu_hot, nu_cold, nu_mean)` for differentially heated opposing
    /// cavity walls.
    ///
    /// Supports opposing fixed-temperature side walls (`left`/`right` on closed x boundaries) or
    /// horizontal walls (`bottom`/`top`). Both `nu_hot` (heat entering fluid at the hot wall) and
    /// `nu_cold` (heat leaving fluid at the cold wall) are positive for hot-to-cold heat transfer,
    /// equal `1.0` in pure 1D steady conduction, and `nu_mean = 0.5 * (nu_hot + nu_cold)`.
    pub fn wall_nusselt_summary(&self) -> Result<(f64, f64, f64), CfdError> {
        let (nx, ny) = (self.flow.nx(), self.flow.ny());
        let cells = nx.checked_mul(ny).ok_or(CfdError::InvalidGrid)?;
        if self.thermal.temperature().len() != cells
            || self.thermal.max_stable_dt(&self.flow) <= 0.0
        {
            return Err(CfdError::InvalidGrid);
        }
        let cfg = self.thermal.config();
        let k_fluid = cfg.rho_cp * cfg.diffusivity;
        if !k_fluid.is_finite() || k_fluid <= 0.0 {
            return Err(CfdError::InvalidPhysics(
                "fluid thermal conductivity must be positive finite",
            ));
        }
        let b = &cfg.boundary;
        let (lx, ly) = (nx as f64 * self.flow.dx(), ny as f64 * self.flow.dy());
        let diag = self.thermal.wall_heat_diagnostics(&self.flow);

        let closed_x = !self.flow.x_periodic() && !self.flow.x_open();
        let (hot_q, hot_len, cold_q, cold_len, l_ref, delta_t) = match (b.left, b.right) {
            (ThermalWallBc::FixedTemperature(t_l), ThermalWallBc::FixedTemperature(t_r))
                if closed_x && t_l != t_r =>
            {
                let (mut q_l, mut len_l) = (0.0, 0.0);
                let (mut q_r, mut len_r) = (0.0, 0.0);
                for s in &diag.samples {
                    if s.cell.0 == 0 && s.normal[0] > 0.5 {
                        q_l += s.q_into_fluid_w_m2 * s.length;
                        len_l += s.length;
                    } else if s.cell.0 + 1 == nx && s.normal[0] < -0.5 {
                        q_r += s.q_into_fluid_w_m2 * s.length;
                        len_r += s.length;
                    }
                }
                if t_l > t_r {
                    (q_l, len_l, -q_r, len_r, lx, t_l - t_r)
                } else {
                    (q_r, len_r, -q_l, len_l, lx, t_r - t_l)
                }
            }
            _ => match (b.bottom, b.top) {
                (ThermalWallBc::FixedTemperature(t_b), ThermalWallBc::FixedTemperature(t_t))
                    if t_b != t_t =>
                {
                    let (mut q_b, mut len_b) = (0.0, 0.0);
                    let (mut q_t, mut len_t) = (0.0, 0.0);
                    for s in &diag.samples {
                        if s.cell.1 == 0 && s.normal[1] > 0.5 {
                            q_b += s.q_into_fluid_w_m2 * s.length;
                            len_b += s.length;
                        } else if s.cell.1 + 1 == ny && s.normal[1] < -0.5 {
                            q_t += s.q_into_fluid_w_m2 * s.length;
                            len_t += s.length;
                        }
                    }
                    if t_b > t_t {
                        (q_b, len_b, -q_t, len_t, ly, t_b - t_t)
                    } else {
                        (q_t, len_t, -q_b, len_b, ly, t_t - t_b)
                    }
                }
                _ => {
                    return Err(CfdError::InvalidPhysics(
                        "wall Nusselt summary requires opposing fixed-temperature walls with distinct temperatures",
                    ));
                }
            },
        };

        if hot_len <= 0.0 || cold_len <= 0.0 || !delta_t.is_finite() || delta_t <= 0.0 {
            return Err(CfdError::InvalidPhysics(
                "heated and cooled walls must have positive exposed length and temperature difference",
            ));
        }

        let nu_hot = (hot_q / hot_len) * l_ref / (k_fluid * delta_t);
        let nu_cold = (cold_q / cold_len) * l_ref / (k_fluid * delta_t);
        let nu_mean = 0.5 * (nu_hot + nu_cold);
        if !(nu_hot.is_finite() && nu_cold.is_finite() && nu_mean.is_finite()) {
            return Err(CfdError::InvalidPhysics("non-finite Nusselt number"));
        }
        Ok((nu_hot, nu_cold, nu_mean))
    }
}
