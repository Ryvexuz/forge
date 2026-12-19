//! Conjugate heat transfer (CHT): partitioned Picard coupling of the `cfd` thermal
//! scalar with the `multiphysics` solid conduction solver (GAP16-01).
//!
//! # Exchange
//!
//! Each Picard iteration is a Dirichlet-Neumann exchange across one fluid wall group:
//!
//! 1. the fluid solves its steady temperature with the interface wall held at the
//!    current wall temperature `T_w` ([`ThermalWallBc::FixedTemperature`]);
//! 2. the length-weighted mean wall heat flux into the solid, `q`, is taken from the
//!    selected [`WallHeatSample`]s;
//! 3. a clone of the base solid problem receives `q` on every interface face
//!    ([`WallHeatFlux`]) and is solved steadily;
//! 4. the area-weighted mean solid interface temperature `T_s` is read back from the
//!    last [`ThermalSolution::walls`] entry;
//! 5. the wall temperature is under-relaxed, `T_w <- (1 - omega) T_w + omega T_s`.
//!
//! The exchange is lumped: one mean flux and one mean temperature cross the
//! interface, which is exact for a uniform interface (1D series conduction) and a
//! first-order coupling otherwise. The fluid is 2D (W per metre of depth), the
//! solid carries its own face areas; only flux densities (W/m^2) and temperatures
//! cross the interface.
//!
//! # Stability
//!
//! Linearize the fluid as `q = (T_f - T_w) / R_fluid` and the solid as
//! `T_s = T_0 + R_solid q`. The relaxed map has slope `1 - omega (1 + R_solid / R_fluid)`,
//! so the iteration converges iff
//!
//! ```text
//! 0 < omega < 2 / (1 + R_solid / R_fluid)
//! ```
//!
//! and converges in one step at `omega = 1 / (1 + R_solid / R_fluid)`. With a solid
//! more resistive than the fluid (`R_solid / R_fluid > 1`) the unrelaxed iteration
//! (`omega = 1`) diverges.
//!
//! # Wall selection
//!
//! [`WallHeatSample`] carries no wall-group tag, so samples are classified by the
//! cell across the face: `(ni, nj) = (i - normal[0], j - normal[1])`. `nj < 0` is the
//! bottom wall, `nj >= ny` the top, `ni < 0` the left, `ni >= nx` the right, and an
//! in-range solid cell an obstacle. On an x-periodic grid the thermal solver wraps
//! `ni` across the `i == 0` / `i == nx - 1` seam, but this classifier does not, so
//! obstacle cells must not touch that seam (their faces across the seam would be
//! dropped or misread as a side wall).

use cfd::{
    ThermalBoundary, ThermalConfig, ThermalScalar, ThermalWallBc, TurbulentFlow, WallHeatSample,
};
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, MultiPhysicsConfig, ThermalSolution, WallHeatFlux,
};

use crate::{FaultTarget, StudioError};

/// Fluid wall group that forms the fluid-solid interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChtWall {
    Bottom,
    Top,
    Left,
    Right,
    Obstacle,
}

impl ChtWall {
    /// Whether the wall face of `sample` belongs to this group on `flow`'s grid.
    fn owns(self, flow: &TurbulentFlow, sample: &WallHeatSample) -> bool {
        let (nx, ny) = (flow.nx() as isize, flow.ny() as isize);
        let (i, j) = sample.cell;
        let ni = i as isize - sample.normal[0] as isize;
        let nj = j as isize - sample.normal[1] as isize;
        let in_range = (0..nx).contains(&ni) && (0..ny).contains(&nj);
        match self {
            Self::Bottom => nj < 0,
            Self::Top => nj >= ny,
            Self::Left => ni < 0,
            Self::Right => ni >= nx,
            Self::Obstacle => in_range && flow.is_solid(ni as usize, nj as usize),
        }
    }

    fn set(self, boundary: &mut ThermalBoundary, bc: ThermalWallBc) {
        match self {
            Self::Bottom => boundary.bottom = bc,
            Self::Top => boundary.top = bc,
            Self::Left => boundary.left = bc,
            Self::Right => boundary.right = bc,
            Self::Obstacle => boundary.obstacle = bc,
        }
    }
}

/// Picard coupling controls for [`solve_cht_picard`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChtConfig {
    /// Fluid wall group coupled to the solid.
    pub wall: ChtWall,
    /// Interface temperature guess for the first fluid solve (K).
    pub initial_wall_t_k: f64,
    /// Under-relaxation factor `omega` in `(0, 1]`.
    pub under_relaxation: f64,
    pub max_picard_iters: usize,
    /// Convergence bound on `|T_solid - T_wall|` (K).
    pub temp_tol_k: f64,
    /// Convergence bound on the relative change of the interface flux between iterations.
    pub flux_tol_rel: f64,
    /// Pseudo-time step cap for each fluid steady solve.
    pub max_fluid_iters: usize,
    /// Each fluid steady solve must reach `|dT/dt| <= fluid_rate_tol` (K/s).
    pub fluid_rate_tol: f64,
    /// Limits passed to [`CoupledThermalProblem::solve_steady`].
    pub solid_limits: MultiPhysicsConfig,
}

/// One Picard iteration.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChtIteration {
    /// 1-based iteration number.
    pub iter: usize,
    /// Wall temperature imposed on the fluid in this iteration (K).
    pub t_wall_k: f64,
    /// Area-weighted mean solid interface temperature returned by the solid (K).
    pub t_solid_k: f64,
    /// Length-weighted mean fluid wall flux into the solid (W/m^2).
    pub q_into_solid_w_m2: f64,
    /// Interface temperature residual `|T_solid - T_wall|` (K).
    pub delta_t_k: f64,
    /// Pseudo-time steps of the fluid steady solve.
    pub fluid_iters: usize,
    /// Final `|dT/dt|` of the fluid steady solve (K/s).
    pub fluid_rate: f64,
    /// [`ThermalScalar::global_energy_balance`] after the fluid solve (W per metre depth).
    pub fluid_energy_residual_w: f64,
    /// [`multiphysics::EnergyBalance::residual_w`] of the solid solve (W).
    pub solid_energy_residual_w: f64,
    /// First-order interface heat imbalance `A_solid * h_fluid * (T_solid - T_wall)` (W):
    /// the change in solid heat input had the fluid seen the solid's temperature,
    /// with `h_fluid` the length-weighted mean sample conductance. Zero at a fixed point.
    pub interface_heat_mismatch_w: f64,
}

/// Result of a converged [`solve_cht_picard`].
#[derive(Debug, Clone, PartialEq)]
pub struct ChtReport {
    pub converged: bool,
    /// Wall temperature of the last fluid solve (K).
    pub wall_temperature_k: f64,
    /// Interface flux of the last fluid solve, positive into the solid (W/m^2).
    pub q_into_solid_w_m2: f64,
    /// Total length of the selected fluid wall faces (m).
    pub interface_length_m: f64,
    /// Solid solution of the last iteration.
    pub solid_solution: ThermalSolution,
    /// Fluid cell temperatures of the last iteration, row-major `nx x ny`.
    pub fluid_temperatures_k: Vec<f64>,
    pub history: Vec<ChtIteration>,
}

fn invalid(detail: impl Into<String>) -> StudioError {
    StudioError::ValidationFailure {
        target: FaultTarget::Multiphysics,
        detail: detail.into(),
    }
}

fn finite_non_negative(x: f64) -> bool {
    x.is_finite() && x >= 0.0
}

fn validate(cfg: &ChtConfig, faces: &[BoundaryFace]) -> Result<(), StudioError> {
    let omega = cfg.under_relaxation;
    if !(omega.is_finite() && omega > 0.0 && omega <= 1.0) {
        return Err(invalid(format!(
            "cht under_relaxation must be finite in (0, 1], got {omega}"
        )));
    }
    if !cfg.initial_wall_t_k.is_finite() {
        return Err(invalid("cht initial_wall_t_k must be finite"));
    }
    if cfg.max_picard_iters == 0 {
        return Err(invalid("cht max_picard_iters must be > 0"));
    }
    if !finite_non_negative(cfg.temp_tol_k) {
        return Err(invalid("cht temp_tol_k must be finite and >= 0"));
    }
    if !finite_non_negative(cfg.flux_tol_rel) {
        return Err(invalid("cht flux_tol_rel must be finite and >= 0"));
    }
    if cfg.max_fluid_iters == 0 {
        return Err(invalid("cht max_fluid_iters must be > 0"));
    }
    if !finite_non_negative(cfg.fluid_rate_tol) {
        return Err(invalid("cht fluid_rate_tol must be finite and >= 0"));
    }
    if faces.is_empty() {
        return Err(invalid("cht needs at least one solid interface face"));
    }
    Ok(())
}

/// Length-weighted `(mean q_into_solid, mean h_eff, total length)` of the selected wall.
fn interface_flux(
    flow: &TurbulentFlow,
    fluid: &ThermalScalar,
    wall: ChtWall,
) -> Result<(f64, f64, f64), StudioError> {
    let diag = fluid.wall_heat_diagnostics(flow);
    let (mut len, mut q, mut h) = (0.0, 0.0, 0.0);
    let mut count = 0usize;
    for s in diag.samples.iter().filter(|s| wall.owns(flow, s)) {
        len += s.length;
        q += s.q_into_solid_w_m2 * s.length;
        h += s.h_eff_w_m2_k * s.length;
        count += 1;
    }
    if count == 0 {
        return Err(invalid(format!(
            "cht wall {wall:?} has no fluid wall samples on this grid"
        )));
    }
    if !(len.is_finite() && len > 0.0) {
        return Err(invalid(format!(
            "cht wall {wall:?} interface length must be positive finite, got {len}"
        )));
    }
    let (q, h) = (q / len, h / len);
    if !(q.is_finite() && h.is_finite()) {
        return Err(StudioError::SolverFailure {
            target: FaultTarget::Cfd,
            detail: format!("cht non-finite interface flux {q} or conductance {h}"),
        });
    }
    Ok((q, h, len))
}

/// Area-weighted `(mean temperature, total area)` of the last wall coupling.
fn solid_interface(sol: &ThermalSolution) -> Result<(f64, f64), StudioError> {
    let solid_err = |detail: String| StudioError::SolverFailure {
        target: FaultTarget::Multiphysics,
        detail,
    };
    let wall = sol
        .walls
        .last()
        .ok_or_else(|| solid_err("cht solid solution has no wall coupling".into()))?;
    let area: f64 = wall.area_m2.iter().sum();
    let weighted: f64 = wall
        .wall_temperature_k
        .iter()
        .zip(&wall.area_m2)
        .map(|(t, a)| t * a)
        .sum();
    let t = weighted / area;
    if !(area.is_finite() && area > 0.0 && t.is_finite()) {
        return Err(solid_err(format!(
            "cht solid interface area {area} / temperature {t} not positive finite"
        )));
    }
    Ok((t, area))
}

/// Steady conjugate heat transfer between `flow`'s thermal field and `solid_base`.
///
/// `fluid_cfg` defines the fluid thermal problem; its `cfg.wall` condition is replaced
/// by the Picard wall temperature each iteration. `solid_base` holds every solid
/// condition except the interface; `solid_interface_faces` are the solid faces that
/// receive the fluid flux. See the module docs for the exchange, wall selection and
/// the stability bound on `cfg.under_relaxation`.
///
/// Fails closed on invalid controls, an empty interface, a fluid steady solve that
/// misses `cfg.fluid_rate_tol`, a solid solver error, or no convergence within
/// `cfg.max_picard_iters` (convergence needs at least two iterations, so a flux change
/// can be measured).
pub fn solve_cht_picard(
    flow: &TurbulentFlow,
    fluid_cfg: ThermalConfig,
    solid_base: &CoupledThermalProblem,
    solid_interface_faces: &[BoundaryFace],
    cfg: &ChtConfig,
) -> Result<ChtReport, StudioError> {
    validate(cfg, solid_interface_faces)?;
    let cfd_err = |e: cfd::CfdError| StudioError::SolverFailure {
        target: FaultTarget::Cfd,
        detail: format!("cht fluid: {e}"),
    };
    let mut fluid = ThermalScalar::new(flow, fluid_cfg).map_err(cfd_err)?;
    let omega = cfg.under_relaxation;
    let mut t_wall = cfg.initial_wall_t_k;
    let mut prev_q: Option<f64> = None;
    let mut history = Vec::with_capacity(cfg.max_picard_iters);

    for iter in 1..=cfg.max_picard_iters {
        // 1. Fluid with the interface at the current wall temperature.
        let mut boundary = fluid.config().boundary.clone();
        cfg.wall
            .set(&mut boundary, ThermalWallBc::FixedTemperature(t_wall));
        fluid.set_boundary(boundary).map_err(cfd_err)?;
        let (fluid_iters, fluid_rate) = fluid
            .solve_steady(flow, cfg.max_fluid_iters, cfg.fluid_rate_tol)
            .map_err(cfd_err)?;
        if fluid_rate.is_nan() || fluid_rate > cfg.fluid_rate_tol {
            return Err(StudioError::ValidationFailure {
                target: FaultTarget::Cfd,
                detail: format!(
                    "cht iteration {iter}: fluid steady rate {fluid_rate:e} > tol {:e} after {fluid_iters} steps",
                    cfg.fluid_rate_tol
                ),
            });
        }
        let fluid_energy_residual_w = fluid.global_energy_balance(flow);

        // 2. Mean interface flux into the solid.
        let (q, h_fluid, interface_length_m) = interface_flux(flow, &fluid, cfg.wall)?;

        // 3. Solid with the fluid flux on its interface faces.
        let mut solid = solid_base.clone();
        solid.add_wall_heat_flux(WallHeatFlux {
            faces: solid_interface_faces.to_vec(),
            q_into_solid_w_m2: vec![q; solid_interface_faces.len()],
        });
        let solid_solution =
            solid
                .solve_steady(&cfg.solid_limits)
                .map_err(|e| StudioError::SolverFailure {
                    target: FaultTarget::Multiphysics,
                    detail: format!("cht solid iteration {iter}: {e}"),
                })?;

        // 4. Solid interface temperature.
        let (t_solid, area) = solid_interface(&solid_solution)?;
        let delta_t = (t_solid - t_wall).abs();
        let dq_rel = prev_q.map_or(f64::INFINITY, |p: f64| {
            let scale = q.abs().max(p.abs());
            if scale > 0.0 {
                (q - p).abs() / scale
            } else {
                0.0
            }
        });

        // 5. Record and relax.
        history.push(ChtIteration {
            iter,
            t_wall_k: t_wall,
            t_solid_k: t_solid,
            q_into_solid_w_m2: q,
            delta_t_k: delta_t,
            fluid_iters,
            fluid_rate,
            fluid_energy_residual_w,
            solid_energy_residual_w: solid_solution.energy.residual_w,
            interface_heat_mismatch_w: area * h_fluid * (t_solid - t_wall),
        });

        // 6. Convergence.
        if iter > 1 && delta_t <= cfg.temp_tol_k && dq_rel <= cfg.flux_tol_rel {
            return Ok(ChtReport {
                converged: true,
                wall_temperature_k: t_wall,
                q_into_solid_w_m2: q,
                interface_length_m,
                solid_solution,
                fluid_temperatures_k: fluid.temperature().to_vec(),
                history,
            });
        }
        let t_next = (1.0 - omega) * t_wall + omega * t_solid;
        if !t_next.is_finite() {
            return Err(invalid(format!(
                "cht iteration {iter}: non-finite wall temperature (omega {omega} unstable?)"
            )));
        }
        t_wall = t_next;
        prev_q = Some(q);
    }

    let last = history.last().map_or(f64::NAN, |h| h.delta_t_k);
    Err(invalid(format!(
        "cht Picard did not converge in {} iterations (last |T_solid - T_wall| = {last:e} K, \
         omega = {omega}; stable for omega < 2 / (1 + R_solid / R_fluid))",
        cfg.max_picard_iters
    )))
}
