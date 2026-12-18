//! Launder–Spalding log-law velocity wall function and `y+` diagnostics (GAP12-01).
//!
//! The wall function replaces the reflected no-slip shear stress of the first fluid
//! point next to a wall with the stress implied by the law of the wall. With
//! `u_tau_k = C_mu^(1/4) k^(1/2)` taken from the turbulent kinetic energy of the
//! wall-adjacent fluid and `y+ = u_tau_k y_p / nu`:
//!
//! * viscous sublayer (`y+ <= y+_crit`): `tau_w = nu u_rel / y_p`;
//! * log layer (`y+ > y+_crit`): `u+ = ln(E y+) / kappa` and
//!   `tau_w = u_tau_k u_rel / u+` (Launder & Spalding 1974).
//!
//! `y+_crit` solves `y+ = ln(E y+) / kappa` by Newton iteration, so both branches give the
//! same stress at the switch (C0 continuity). `tau_w` is signed like `u_rel`, the
//! tangential fluid velocity relative to the wall. In the log layer the equilibrium
//! production of `k` is `P_k = |tau_w| u_tau_k / (kappa y_p)`; it equals the
//! local-equilibrium dissipation `C_mu^(3/4) k^(3/2) / (kappa y_p)` when the velocity
//! follows the log law. In the viscous sublayer turbulent production is taken as zero.

use std::f64::consts::E;

use crate::solver::CfdError;

/// Constants of the Launder–Spalding wall function.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallFunctionParams {
    /// Von Karman constant.
    pub kappa: f64,
    /// Log-law roughness constant `E` (smooth wall).
    pub e_wall: f64,
    /// `C_mu` used in `u_tau_k = C_mu^(1/4) k^(1/2)`.
    pub c_mu: f64,
}

impl Default for WallFunctionParams {
    fn default() -> Self {
        Self {
            kappa: 0.41,
            e_wall: 9.793,
            c_mu: 0.09,
        }
    }
}

impl WallFunctionParams {
    /// Rejects non-finite or non-positive constants, and `e_wall <= e * kappa`, for which
    /// the line `u+ = y+` does not cross the log law above `y+ = 1 / kappa`.
    pub fn validate(&self) -> Result<(), CfdError> {
        if [self.kappa, self.e_wall, self.c_mu]
            .iter()
            .any(|x| !x.is_finite() || *x <= 0.0)
        {
            return Err(CfdError::InvalidPhysics(
                "wall-function constants must be positive and finite",
            ));
        }
        if self.e_wall <= E * self.kappa {
            return Err(CfdError::InvalidPhysics(
                "wall-function E must exceed e * kappa for a sublayer/log-law crossing",
            ));
        }
        Ok(())
    }

    /// Larger root of `y+ = ln(E y+) / kappa`, the sublayer/log-law switch point.
    ///
    /// `f(y) = y - ln(E y) / kappa` is convex with its minimum at `1 / kappa`; Newton
    /// started right of the root converges monotonically.
    pub fn y_plus_crit(&self) -> Result<f64, CfdError> {
        self.validate()?;
        Ok(self.y_plus_crit_unchecked())
    }

    fn y_plus_crit_unchecked(&self) -> f64 {
        let f = |y: f64| y - (self.e_wall * y).ln() / self.kappa;
        let mut y = 2.0 / self.kappa;
        while f(y) < 0.0 {
            y *= 2.0;
        }
        for _ in 0..100 {
            let step = f(y) / (1.0 - 1.0 / (self.kappa * y));
            y -= step;
            if step.abs() <= 1e-15 * y {
                break;
            }
        }
        y
    }

    /// Evaluate the wall function at one wall-adjacent point.
    pub fn evaluate(&self, input: &WallPointInput) -> Result<WallPointResult, CfdError> {
        self.validate()?;
        input.validate()?;
        Ok(self.evaluate_with_crit(input, self.y_plus_crit_unchecked()))
    }

    /// Evaluation with validated parameters and input and a precomputed `y+_crit`.
    pub(crate) fn evaluate_with_crit(&self, input: &WallPointInput, crit: f64) -> WallPointResult {
        let WallPointInput { u_rel, y_p, k, nu } = *input;
        let u_tau_k = self.c_mu.sqrt().sqrt() * k.sqrt();
        let y_plus_k = u_tau_k * y_p / nu;
        let eps_wall = u_tau_k.powi(3) / (self.kappa * y_p);
        let log_layer = y_plus_k > crit;
        let (u_plus, nu_wall_eff) = if log_layer {
            let u_plus = (self.e_wall * y_plus_k).ln() / self.kappa;
            (u_plus, u_tau_k * y_p / u_plus)
        } else {
            (y_plus_k, nu)
        };
        let tau_w = nu_wall_eff * u_rel / y_p;
        let u_tau = tau_w.abs().sqrt();
        let p_k_wall = if log_layer {
            tau_w.abs() * u_tau_k / (self.kappa * y_p)
        } else {
            0.0
        };
        WallPointResult {
            log_layer,
            u_tau_k,
            y_plus_k,
            u_plus,
            tau_w,
            nu_wall_eff,
            u_tau,
            y_plus_tau: u_tau * y_p / nu,
            p_k_wall,
            eps_wall,
        }
    }
}

/// Wall treatment of the tangential velocity in [`crate::TurbulentFlow`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum WallTreatment {
    /// Reflected no-slip ghost velocities (the original behavior).
    #[default]
    NoSlip,
    /// Launder–Spalding log-law wall function on wall-adjacent tangential faces.
    LaunderSpalding(WallFunctionParams),
}

/// State of one wall-adjacent point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallPointInput {
    /// Tangential fluid velocity relative to the wall.
    pub u_rel: f64,
    /// Distance from the wall to the point (`> 0`).
    pub y_p: f64,
    /// Turbulent kinetic energy at the point (`>= 0`).
    pub k: f64,
    /// Molecular kinematic viscosity (`> 0`).
    pub nu: f64,
}

impl WallPointInput {
    fn validate(&self) -> Result<(), CfdError> {
        let finite = [self.u_rel, self.y_p, self.k, self.nu]
            .iter()
            .all(|x| x.is_finite());
        if !finite || self.y_p <= 0.0 || self.nu <= 0.0 || self.k < 0.0 {
            return Err(CfdError::InvalidPhysics(
                "wall point needs finite u_rel, y_p > 0, nu > 0 and k >= 0",
            ));
        }
        Ok(())
    }
}

/// Wall-function output at one point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallPointResult {
    /// `y_plus_k > y+_crit`.
    pub log_layer: bool,
    /// `C_mu^(1/4) k^(1/2)`.
    pub u_tau_k: f64,
    /// `u_tau_k y_p / nu`.
    pub y_plus_k: f64,
    /// Law-of-the-wall `u+` at `y_plus_k` (`y+` in the sublayer, log law above).
    pub u_plus: f64,
    /// Wall shear stress (kinematic), signed like `u_rel`.
    pub tau_w: f64,
    /// Effective wall viscosity `tau_w y_p / u_rel` (`nu` in the sublayer).
    pub nu_wall_eff: f64,
    /// `sqrt(|tau_w|)`.
    pub u_tau: f64,
    /// `u_tau y_p / nu`.
    pub y_plus_tau: f64,
    /// Equilibrium production of `k` (zero in the sublayer).
    pub p_k_wall: f64,
    /// Local-equilibrium dissipation `C_mu^(3/4) k^(3/2) / (kappa y_p)`.
    pub eps_wall: f64,
}

/// One wall shear sample, located at the wall point where the momentum predictor applies it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WallSample {
    /// Wall point coordinates (a cell corner on the wall).
    pub x: f64,
    pub y: f64,
    /// Unit wall normal pointing into the fluid.
    pub normal: [f64; 2],
    /// Wall segment length represented by the sample.
    pub length: f64,
    /// Distance of the velocity point from the wall.
    pub y_p: f64,
    /// Tangential velocity relative to the wall (`u` for horizontal walls, `v` for vertical).
    pub u_rel: f64,
    /// Turbulent kinetic energy at the velocity point.
    pub k: f64,
    /// Applied wall shear stress, signed like `u_rel`. The fluid feels `-tau_w * length`
    /// along the wall tangent.
    pub tau_w: f64,
    /// Applied effective wall viscosity.
    pub nu_wall_eff: f64,
    /// `sqrt(|tau_w|)`.
    pub u_tau: f64,
    /// `C_mu^(1/4) k^(1/2) y_p / nu`.
    pub y_plus_k: f64,
    /// `u_tau y_p / nu`.
    pub y_plus_tau: f64,
    /// Law-of-the-wall `u+` at `y_plus_k`.
    pub u_plus: f64,
    /// `y_plus_k > y+_crit`.
    pub log_layer: bool,
}

/// Wall shear and `y+` summary of a [`crate::TurbulentFlow`] state.
#[derive(Debug, Clone, PartialEq)]
pub struct WallDiagnostics {
    pub treatment: WallTreatment,
    /// Sublayer/log-law switch. For `NoSlip` it uses default constants (diagnostic only).
    pub y_plus_crit: f64,
    pub samples: Vec<WallSample>,
    /// Samples with `y_plus_k <= y_plus_crit`.
    pub viscous_count: usize,
    /// Samples with `y_plus_k > y_plus_crit`.
    pub log_count: usize,
    /// Extremes and mean of `y_plus_k` (zero when there are no samples).
    pub min_y_plus: f64,
    pub max_y_plus: f64,
    pub mean_y_plus: f64,
    /// Largest applied effective wall viscosity (zero when there are no samples).
    pub max_nu_wall_eff: f64,
    /// Total force per unit depth that the walls exert on the fluid.
    pub wall_force: [f64; 2],
}

impl WallDiagnostics {
    pub(crate) fn from_samples(
        treatment: WallTreatment,
        y_plus_crit: f64,
        samples: Vec<WallSample>,
    ) -> Self {
        let log_count = samples.iter().filter(|s| s.log_layer).count();
        let n = samples.len();
        let (mut min_y, mut max_y, mut sum_y, mut max_nu) = (f64::INFINITY, 0.0_f64, 0.0, 0.0_f64);
        let mut force = [0.0; 2];
        for s in &samples {
            min_y = min_y.min(s.y_plus_k);
            max_y = max_y.max(s.y_plus_k);
            sum_y += s.y_plus_k;
            max_nu = max_nu.max(s.nu_wall_eff);
            // Horizontal walls (normal along y) carry x traction, vertical walls y traction.
            let axis = usize::from(s.normal[0] != 0.0);
            force[axis] -= s.tau_w * s.length;
        }
        Self {
            treatment,
            y_plus_crit,
            viscous_count: n - log_count,
            log_count,
            min_y_plus: if n > 0 { min_y } else { 0.0 },
            max_y_plus: max_y,
            mean_y_plus: if n > 0 { sum_y / n as f64 } else { 0.0 },
            max_nu_wall_eff: max_nu,
            wall_force: force,
            samples,
        }
    }
}
