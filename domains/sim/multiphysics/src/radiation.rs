//! Stefan-Boltzmann radiative boundary condition and a damped Newton-Raphson
//! steady solver for the resulting nonlinear conduction problem.
//!
//! A [`RadiativeFace`] is a gray, diffuse face that sees a large isothermal
//! enclosure at `ambient_k` (view factor 1). The net heat into the solid per
//! unit area is `eps * sigma * (T_amb^4 - T^4)`, with `T` in kelvin.
//!
//! The face term uses nodal (lumped) quadrature: every node of a face of area
//! `A` with `nn` nodes receives `eps * sigma * A / nn * (T_amb^4 - T_n^4)`.
//! The discrete residual, its exact tangent `4 * eps * sigma * A / nn * T_n^3`
//! and the reported face heat flows all use this same rule, so the energy
//! balance closes to the Newton tolerance.
//!
//! [`CoupledThermalProblem::solve_steady_nonlinear`] solves
//! `R(T) = f + r(T) - K T = 0` on the free nodes, where `K` holds conduction
//! and Robin terms, `f` the linear loads and `r(T)` the radiation. Each
//! iteration solves `(K + D(T)) dT = R(T)` with `D` the radiative tangent,
//! then halves the step until every temperature stays positive and the
//! residual norm decreases (Armijo condition on `|R|`).
//!
//! The linear [`CoupledThermalProblem::solve_steady`] and
//! [`CoupledThermalProblem::solve_transient`] reject problems with radiative
//! faces instead of silently dropping them.
//!
//! [`CoupledThermalProblem::solve_transient_nonlinear`] integrates
//! `C dT/dt = f + r(T) - K T` by backward Euler. Step `k` solves
//! `R(T) = f + (C / dt) T^{k-1} + r(T) - (K + C / dt) T = 0` with the same
//! damped Newton iteration and tangent `K + C / dt + D(T)`, warm-started from
//! `T^{k-1}`. With `rho * cp > 0` the capacity term makes the tangent
//! nonsingular, so no Dirichlet, Robin or radiative anchor is needed.

use super::{Assembly, BoundaryFace, CoupledThermalProblem, ThermalSolution, invalid, map_solver};
use crate::{MultiPhysicsConfig, MultiPhysicsError};
use fem::CsrBuilder;
use std::collections::BTreeMap;

/// Stefan-Boltzmann constant, W/(m^2 K^4) (CODATA 2018, exact in SI).
pub const STEFAN_BOLTZMANN_W_M2_K4: f64 = 5.670_374_419e-8;

/// Gray-body radiation from a boundary face to an enclosure at `ambient_k`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RadiativeFace {
    pub face: BoundaryFace,
    /// Hemispherical emissivity in `(0, 1]`.
    pub emissivity: f64,
    /// Enclosure temperature, K, finite and positive.
    pub ambient_k: f64,
}

impl RadiativeFace {
    /// Validated constructor. Fails unless `emissivity` is finite and in
    /// `(0, 1]` and `ambient_k` is finite and positive.
    pub fn new(
        face: BoundaryFace,
        emissivity: f64,
        ambient_k: f64,
    ) -> Result<Self, MultiPhysicsError> {
        let f = Self {
            face,
            emissivity,
            ambient_k,
        };
        f.validate()?;
        Ok(f)
    }

    fn validate(&self) -> Result<(), MultiPhysicsError> {
        if !(self.emissivity.is_finite() && self.emissivity > 0.0 && self.emissivity <= 1.0) {
            return Err(invalid("radiative emissivity must be finite and in (0, 1]"));
        }
        if !(self.ambient_k.is_finite() && self.ambient_k > 0.0) {
            return Err(invalid(
                "radiative ambient must be finite and positive kelvin",
            ));
        }
        Ok(())
    }

    /// Net flux into the solid at surface temperature `t_k`, W/m^2.
    #[must_use]
    pub fn net_flux_in_w_m2(&self, t_k: f64) -> f64 {
        self.emissivity * STEFAN_BOLTZMANN_W_M2_K4 * (self.ambient_k.powi(4) - t_k.powi(4))
    }

    /// `-d(net_flux_in)/dT = 4 * eps * sigma * T^3`, W/(m^2 K).
    #[must_use]
    pub fn tangent_w_m2_k(&self, t_k: f64) -> f64 {
        4.0 * self.emissivity * STEFAN_BOLTZMANN_W_M2_K4 * t_k.powi(3)
    }
}

/// Newton-Raphson controls for
/// [`CoupledThermalProblem::solve_steady_nonlinear_with`].
#[derive(Debug, Clone, PartialEq)]
pub struct NonlinearThermalOptions {
    /// Maximum Newton steps. At least 1.
    pub max_iterations: usize,
    /// Maximum step halvings per Newton step.
    pub max_step_halvings: usize,
    /// Converged when `|R|_2 <= residual_abs_tol_w + residual_rel_tol * scale`,
    /// where `scale` sums the magnitudes of the individual nodal heat flows
    /// (`|f_i| + |r_i| + sum_j |K_ij T_j|`) over the free nodes.
    pub residual_abs_tol_w: f64,
    pub residual_rel_tol: f64,
    /// Round-off safety net: a full Newton step with
    /// `max |dT| <= step_rel_tol * max T` is taken and ends the iteration
    /// even if the residual sits on its round-off floor above the residual
    /// tolerance. The step is taken only if every temperature stays finite
    /// positive kelvin and the residual stays finite; otherwise the damped
    /// line search handles it. Zero disables it.
    pub step_rel_tol: f64,
    /// Starting temperatures, one per node, finite and positive kelvin. Fixed
    /// nodes are overwritten with their fixed value. `None` starts from the
    /// mean of the fixed and radiative ambient temperatures.
    pub initial_k: Option<Vec<f64>>,
}

impl Default for NonlinearThermalOptions {
    fn default() -> Self {
        Self {
            max_iterations: 50,
            max_step_halvings: 40,
            residual_abs_tol_w: 1e-12,
            residual_rel_tol: 1e-13,
            step_rel_tol: 1e-13,
            initial_k: None,
        }
    }
}

/// Converged nonlinear steady solution with Newton diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct NonlinearThermalSolution {
    /// Temperatures, heat flows and the energy balance, whose `radiation_w`
    /// is the sum of `radiation_heat_in_w`.
    pub thermal: ThermalSolution,
    /// Net heat into the solid through each radiative face, in `add_radiation` order.
    pub radiation_heat_in_w: Vec<f64>,
    /// Newton steps taken.
    pub iterations: usize,
    /// Total step halvings over all Newton steps.
    pub step_halvings: usize,
    /// Final free-node residual norm `|R|_2`, W.
    pub residual_norm_w: f64,
    /// Convergence threshold for the final residual, W.
    pub tolerance_w: f64,
    /// True if the iteration ended on the `step_rel_tol` criterion rather
    /// than `residual_norm_w <= tolerance_w`.
    pub converged_on_step: bool,
    /// `max |dT|` of the last Newton step taken, K (zero if none).
    pub last_step_k: f64,
    /// `|R|_2` at the start and after every Newton step, W.
    pub residual_history_w: Vec<f64>,
}

/// Nodes and area of each radiative face.
type RadFaces = Vec<(Vec<usize>, f64)>;

/// Residual `f + r(T) - K T` per node and the free-node flow scale.
fn residual(
    p: &CoupledThermalProblem,
    asm: &Assembly,
    rad: &RadFaces,
    temps: &[f64],
    free: &[bool],
) -> (Vec<f64>, f64) {
    let mut r = asm.load.clone();
    let mut scale = vec![0.0; temps.len()];
    for (s, f) in scale.iter_mut().zip(&asm.load) {
        *s += f.abs();
    }
    for (face, (nodes, area)) in p.radiation.iter().zip(rad) {
        let w = area / nodes.len() as f64;
        for &n in nodes {
            let q = w * face.net_flux_in_w_m2(temps[n]);
            r[n] += q;
            scale[n] += q.abs();
        }
    }
    for (i, row) in asm.stiffness.iter().enumerate() {
        for (&j, &k) in row {
            r[i] -= k * temps[j];
            scale[i] += (k * temps[j]).abs();
        }
    }
    let scale = scale
        .iter()
        .zip(free)
        .filter(|&(_, &f)| f)
        .map(|(s, _)| s)
        .sum();
    (r, scale)
}

fn free_norm(r: &[f64], free: &[bool]) -> f64 {
    r.iter()
        .zip(free)
        .filter(|&(_, &f)| f)
        .map(|(v, _)| v * v)
        .sum::<f64>()
        .sqrt()
}

impl CoupledThermalProblem {
    /// Adds gray-body radiation from `face` to an enclosure at `ambient_k`.
    /// Fails closed (and adds nothing) unless `emissivity` is finite in
    /// `(0, 1]` and `ambient_k` is finite and positive kelvin. The face itself
    /// is checked at solve time. Only
    /// [`Self::solve_steady_nonlinear`] accepts radiative faces.
    /// [`Self::solve_transient_nonlinear`] accepts them as well.
    pub fn add_radiation(
        &mut self,
        face: BoundaryFace,
        emissivity: f64,
        ambient_k: f64,
    ) -> Result<&mut Self, MultiPhysicsError> {
        self.radiation
            .push(RadiativeFace::new(face, emissivity, ambient_k)?);
        Ok(self)
    }

    /// Radiative faces in `add_radiation` order.
    #[must_use]
    pub fn radiative_faces(&self) -> &[RadiativeFace] {
        &self.radiation
    }

    pub(super) fn reject_radiation(&self) -> Result<(), MultiPhysicsError> {
        if self.radiation.is_empty() {
            Ok(())
        } else {
            Err(invalid(
                "radiative faces are nonlinear: use solve_steady_nonlinear",
            ))
        }
    }

    /// Assembly, radiative face geometry and free-node mask.
    fn nonlinear_setup(
        &self,
        limits: &MultiPhysicsConfig,
    ) -> Result<(Assembly, RadFaces, Vec<bool>), MultiPhysicsError> {
        let asm = self.assemble(limits, false)?;
        let rad = self
            .radiation
            .iter()
            .map(|f| {
                f.validate()?;
                self.face_geometry(f.face)
            })
            .collect::<Result<RadFaces, _>>()?;
        if self.fixed.iter().any(|&(_, t)| t <= 0.0) {
            return Err(invalid(
                "nonlinear solve needs positive kelvin fixed temperatures",
            ));
        }
        let mut free = vec![true; asm.load.len()];
        for &(n, _) in &self.fixed {
            free[n] = false;
        }
        Ok((asm, rad, free))
    }

    fn check_temps(&self, temps_k: &[f64]) -> Result<(), MultiPhysicsError> {
        if temps_k.len() != self.node_count() {
            return Err(invalid("one temperature per node"));
        }
        if temps_k.iter().any(|t| !(t.is_finite() && *t > 0.0)) {
            return Err(invalid("temperatures must be finite and positive kelvin"));
        }
        Ok(())
    }

    /// Nodal steady residual `f + r(T) - K T`, W: net heat into each node,
    /// including conduction, Robin, prescribed, wall and radiative terms.
    /// Zero at free nodes for a converged solution; at a fixed node it is
    /// minus the heat the support supplies.
    pub fn nonlinear_residual_w(
        &self,
        limits: &MultiPhysicsConfig,
        temps_k: &[f64],
    ) -> Result<Vec<f64>, MultiPhysicsError> {
        self.check_temps(temps_k)?;
        let (asm, rad, free) = self.nonlinear_setup(limits)?;
        Ok(residual(self, &asm, &rad, temps_k, &free).0)
    }

    /// Exact tangent product `(K + D(T)) v`, where
    /// `D = diag(4 eps sigma A / nn T^3)` is the radiative tangent: the
    /// negated derivative of [`Self::nonlinear_residual_w`] along `v`.
    pub fn nonlinear_tangent_apply(
        &self,
        limits: &MultiPhysicsConfig,
        temps_k: &[f64],
        v: &[f64],
    ) -> Result<Vec<f64>, MultiPhysicsError> {
        self.check_temps(temps_k)?;
        if v.len() != temps_k.len() || v.iter().any(|x| !x.is_finite()) {
            return Err(invalid("direction must be finite, one value per node"));
        }
        let (asm, rad, _) = self.nonlinear_setup(limits)?;
        let mut out = vec![0.0; v.len()];
        for (i, row) in asm.stiffness.iter().enumerate() {
            out[i] = row.iter().map(|(&j, &k)| k * v[j]).sum();
        }
        for (d, n) in self.radiative_diagonal(&rad, temps_k) {
            out[n] += d * v[n];
        }
        Ok(out)
    }

    /// `(tangent, node)` contributions of every radiative face node.
    fn radiative_diagonal(&self, rad: &RadFaces, temps: &[f64]) -> Vec<(f64, usize)> {
        let mut out = Vec::new();
        for (face, (nodes, area)) in self.radiation.iter().zip(rad) {
            let w = area / nodes.len() as f64;
            out.extend(
                nodes
                    .iter()
                    .map(|&n| (w * face.tangent_w_m2_k(temps[n]), n)),
            );
        }
        out
    }

    /// Steady conduction with radiative faces, by damped Newton-Raphson with
    /// default [`NonlinearThermalOptions`]. Works without radiative faces
    /// too (one Newton step solves the linear problem).
    pub fn solve_steady_nonlinear(
        &self,
        limits: &MultiPhysicsConfig,
    ) -> Result<NonlinearThermalSolution, MultiPhysicsError> {
        self.solve_steady_nonlinear_with(limits, &NonlinearThermalOptions::default())
    }

    /// [`Self::solve_steady_nonlinear`] with explicit Newton controls.
    ///
    /// Fails closed on invalid inputs, non-positive kelvin fixed or initial
    /// temperatures, a non-finite (for example overflowing) residual, an
    /// unanchored part, a line search that cannot reduce
    /// the residual within `max_step_halvings`, and no convergence within
    /// `max_iterations` (all [`MultiPhysicsError::InvalidParams`] except the
    /// unanchored case, which is [`MultiPhysicsError::SingularSystem`]).
    pub fn solve_steady_nonlinear_with(
        &self,
        limits: &MultiPhysicsConfig,
        opts: &NonlinearThermalOptions,
    ) -> Result<NonlinearThermalSolution, MultiPhysicsError> {
        if opts.max_iterations == 0 {
            return Err(invalid("nonlinear solve needs max_iterations >= 1"));
        }
        let tol_ok = |t: f64| t.is_finite() && t >= 0.0;
        if !tol_ok(opts.residual_abs_tol_w)
            || !tol_ok(opts.residual_rel_tol)
            || !tol_ok(opts.step_rel_tol)
            || opts.residual_abs_tol_w + opts.residual_rel_tol <= 0.0
        {
            return Err(invalid(
                "nonlinear tolerances must be finite, non-negative and not both zero",
            ));
        }
        let (asm, rad, free) = self.nonlinear_setup(limits)?;
        let anchors: Vec<usize> = rad.iter().map(|(nodes, _)| nodes[0]).collect();
        self.check_anchored_with(&asm, &anchors)?;

        let n = asm.load.len();
        let mut temps = match &opts.initial_k {
            Some(t) => {
                self.check_temps(t)?;
                t.clone()
            }
            None => {
                let refs: Vec<f64> = self
                    .fixed
                    .iter()
                    .map(|&(_, t)| t)
                    .chain(self.radiation.iter().map(|f| f.ambient_k))
                    .collect();
                if refs.is_empty() {
                    return Err(invalid(
                        "nonlinear solve without fixed or radiative faces needs initial_k",
                    ));
                }
                vec![refs.iter().sum::<f64>() / refs.len() as f64; n]
            }
        };
        for &(node, t) in &self.fixed {
            temps[node] = t;
        }
        let zero_bcs: Vec<(usize, f64)> = self.fixed.iter().map(|&(node, _)| (node, 0.0)).collect();

        let (mut r, mut scale) = residual(self, &asm, &rad, &temps, &free);
        let mut norm = free_norm(&r, &free);
        let threshold = |scale: f64| opts.residual_abs_tol_w + opts.residual_rel_tol * scale;
        let finite = |norm: f64, scale: f64| {
            norm.is_finite() && scale.is_finite() && threshold(scale).is_finite()
        };
        // Residual, scale and norm at a candidate iterate, or `None` unless
        // every temperature is finite positive kelvin and all three are finite.
        let evaluate = |trial: &[f64]| {
            if trial.iter().any(|t| !(t.is_finite() && *t > 0.0)) {
                return None;
            }
            let (tr, ts) = residual(self, &asm, &rad, trial, &free);
            let tn = free_norm(&tr, &free);
            finite(tn, ts).then_some((tr, ts, tn))
        };
        let mut history = vec![norm];
        let mut iterations = 0;
        let mut halvings = 0;
        let mut converged_on_step = false;
        let mut last_step_k = 0.0;
        loop {
            // Checked first: an overflowing residual gives `inf <= inf`.
            if !finite(norm, scale) {
                return Err(invalid("nonlinear thermal residual is not finite"));
            }
            if norm <= threshold(scale) {
                break;
            }
            if iterations == opts.max_iterations {
                return Err(invalid(
                    "nonlinear thermal solve did not converge within max_iterations",
                ));
            }
            iterations += 1;
            let mut builder = CsrBuilder::new(n, n).map_err(map_solver)?;
            for (i, row) in asm.stiffness.iter().enumerate() {
                for (&j, &k) in row {
                    builder.add_entry(i, j, k);
                }
            }
            for (d, node) in self.radiative_diagonal(&rad, &temps) {
                builder.add_entry(node, node, d);
            }
            let mut rhs = r.clone();
            for &(node, _) in &self.fixed {
                rhs[node] = 0.0;
            }
            let (step, _) = builder
                .solve_with_reactions(rhs, &zero_bcs)
                .map_err(map_solver)?;
            let step_max = step.iter().map(|d| d.abs()).fold(0.0, f64::max);
            let t_max = temps.iter().copied().fold(0.0, f64::max);
            if opts.step_rel_tol > 0.0 && step_max <= opts.step_rel_tol * t_max {
                let trial: Vec<f64> = temps.iter().zip(&step).map(|(t, d)| t + d).collect();
                // A full step to non-positive or non-finite kelvin, or to a
                // non-finite residual, falls through to the line search.
                if let Some((tr, ts, tn)) = evaluate(&trial) {
                    temps = trial;
                    (r, scale, norm) = (tr, ts, tn);
                    history.push(norm);
                    last_step_k = step_max;
                    converged_on_step = true;
                    break;
                }
            }
            let mut alpha = 1.0;
            let mut accepted = false;
            for h in 0..=opts.max_step_halvings {
                if h > 0 {
                    alpha *= 0.5;
                    halvings += 1;
                }
                let trial: Vec<f64> = temps
                    .iter()
                    .zip(&step)
                    .map(|(t, s)| t + alpha * s)
                    .collect();
                let Some((tr, ts, tn)) = evaluate(&trial) else {
                    continue;
                };
                if tn <= (1.0 - 1e-4 * alpha) * norm || tn <= threshold(ts) {
                    temps = trial;
                    last_step_k = alpha * step_max;
                    (r, scale, norm) = (tr, ts, tn);
                    accepted = true;
                    break;
                }
            }
            if !accepted {
                return Err(invalid(
                    "nonlinear thermal line search failed to reduce the residual",
                ));
            }
            history.push(norm);
        }

        let reactions: Vec<f64> = self.fixed.iter().map(|&(node, _)| -r[node]).collect();
        let radiation_heat_in_w: Vec<f64> = self
            .radiation
            .iter()
            .zip(&rad)
            .map(|(face, (nodes, area))| {
                let w = area / nodes.len() as f64;
                nodes
                    .iter()
                    .map(|&node| w * face.net_flux_in_w_m2(temps[node]))
                    .sum()
            })
            .collect();
        let tolerance_w = threshold(scale);
        let thermal =
            self.post_with_radiation(&asm, 0.0, temps, reactions, 0.0, &radiation_heat_in_w);
        Ok(NonlinearThermalSolution {
            thermal,
            radiation_heat_in_w,
            iterations,
            step_halvings: halvings,
            residual_norm_w: norm,
            tolerance_w,
            residual_history_w: history,
            converged_on_step,
            last_step_k,
        })
    }
}

/// Sparse rows of an effective operator, such as `K + C / dt`.
type Rows = [BTreeMap<usize, f64>];

/// Residual `b + r(T) - A T` per node and the free-node flow scale for an
/// effective operator `A` and load `b` (the transient counterpart of
/// [`residual`], whose `A = K` and `b = f`).
fn residual_with(
    p: &CoupledThermalProblem,
    op: &Rows,
    load: &[f64],
    rad: &RadFaces,
    temps: &[f64],
    free: &[bool],
) -> (Vec<f64>, f64) {
    let mut r = load.to_vec();
    let mut scale: Vec<f64> = load.iter().map(|f| f.abs()).collect();
    for (face, (nodes, area)) in p.radiation.iter().zip(rad) {
        let w = area / nodes.len() as f64;
        for &n in nodes {
            let q = w * face.net_flux_in_w_m2(temps[n]);
            r[n] += q;
            scale[n] += q.abs();
        }
    }
    for (i, row) in op.iter().enumerate() {
        for (&j, &a) in row {
            r[i] -= a * temps[j];
            scale[i] += (a * temps[j]).abs();
        }
    }
    let scale = scale
        .iter()
        .zip(free)
        .filter(|&(_, &f)| f)
        .map(|(s, _)| s)
        .sum();
    (r, scale)
}

/// Converged damped Newton iterate and its diagnostics.
struct NewtonOutcome {
    temps: Vec<f64>,
    residual: Vec<f64>,
    norm: f64,
    tolerance_w: f64,
    iterations: usize,
    halvings: usize,
    converged_on_step: bool,
    last_step_k: f64,
    history: Vec<f64>,
}

/// Checks the Newton controls shared by the nonlinear solvers.
fn check_options(opts: &NonlinearThermalOptions) -> Result<(), MultiPhysicsError> {
    if opts.max_iterations == 0 {
        return Err(invalid("nonlinear solve needs max_iterations >= 1"));
    }
    let tol_ok = |t: f64| t.is_finite() && t >= 0.0;
    if !tol_ok(opts.residual_abs_tol_w)
        || !tol_ok(opts.residual_rel_tol)
        || !tol_ok(opts.step_rel_tol)
        || opts.residual_abs_tol_w + opts.residual_rel_tol <= 0.0
    {
        return Err(invalid(
            "nonlinear tolerances must be finite, non-negative and not both zero",
        ));
    }
    Ok(())
}

/// Damped Newton-Raphson on `R(T) = b + r(T) - A T` over the free nodes,
/// from `temps` (fixed nodes already at their fixed value). Each iteration
/// solves `(A + D(T)) dT = R(T)` and halves the step until every temperature
/// stays finite positive kelvin and `|R|_2` decreases (Armijo), exactly as
/// [`CoupledThermalProblem::solve_steady_nonlinear_with`] does for `A = K`.
fn damped_newton(
    p: &CoupledThermalProblem,
    op: &Rows,
    load: &[f64],
    rad: &RadFaces,
    free: &[bool],
    mut temps: Vec<f64>,
    opts: &NonlinearThermalOptions,
) -> Result<NewtonOutcome, MultiPhysicsError> {
    let n = load.len();
    let zero_bcs: Vec<(usize, f64)> = p.fixed.iter().map(|&(node, _)| (node, 0.0)).collect();
    let threshold = |scale: f64| opts.residual_abs_tol_w + opts.residual_rel_tol * scale;
    let finite = |norm: f64, scale: f64| {
        norm.is_finite() && scale.is_finite() && threshold(scale).is_finite()
    };
    // Residual, scale and norm at a candidate iterate, or `None` unless every
    // temperature is finite positive kelvin and all three are finite.
    let evaluate = |trial: &[f64]| {
        if trial.iter().any(|t| !(t.is_finite() && *t > 0.0)) {
            return None;
        }
        let (tr, ts) = residual_with(p, op, load, rad, trial, free);
        let tn = free_norm(&tr, free);
        finite(tn, ts).then_some((tr, ts, tn))
    };
    let (mut r, mut scale) = residual_with(p, op, load, rad, &temps, free);
    let mut norm = free_norm(&r, free);
    let mut history = vec![norm];
    let mut iterations = 0;
    let mut halvings = 0;
    let mut converged_on_step = false;
    let mut last_step_k = 0.0;
    loop {
        // Checked first: an overflowing residual gives `inf <= inf`.
        if !finite(norm, scale) {
            return Err(invalid("nonlinear thermal residual is not finite"));
        }
        if norm <= threshold(scale) {
            break;
        }
        if iterations == opts.max_iterations {
            return Err(invalid(
                "nonlinear thermal solve did not converge within max_iterations",
            ));
        }
        iterations += 1;
        let mut builder = CsrBuilder::new(n, n).map_err(map_solver)?;
        for (i, row) in op.iter().enumerate() {
            for (&j, &a) in row {
                builder.add_entry(i, j, a);
            }
        }
        for (d, node) in p.radiative_diagonal(rad, &temps) {
            builder.add_entry(node, node, d);
        }
        let mut rhs = r.clone();
        for &(node, _) in &p.fixed {
            rhs[node] = 0.0;
        }
        let (step, _) = builder
            .solve_with_reactions(rhs, &zero_bcs)
            .map_err(map_solver)?;
        let step_max = step.iter().map(|d| d.abs()).fold(0.0, f64::max);
        let t_max = temps.iter().copied().fold(0.0, f64::max);
        if opts.step_rel_tol > 0.0 && step_max <= opts.step_rel_tol * t_max {
            let trial: Vec<f64> = temps.iter().zip(&step).map(|(t, d)| t + d).collect();
            // A full step to non-positive or non-finite kelvin, or to a
            // non-finite residual, falls through to the line search.
            if let Some((tr, ts, tn)) = evaluate(&trial) {
                temps = trial;
                (r, scale, norm) = (tr, ts, tn);
                history.push(norm);
                last_step_k = step_max;
                converged_on_step = true;
                break;
            }
        }
        let mut alpha = 1.0;
        let mut accepted = false;
        for h in 0..=opts.max_step_halvings {
            if h > 0 {
                alpha *= 0.5;
                halvings += 1;
            }
            let trial: Vec<f64> = temps
                .iter()
                .zip(&step)
                .map(|(t, s)| t + alpha * s)
                .collect();
            let Some((tr, ts, tn)) = evaluate(&trial) else {
                continue;
            };
            if tn <= (1.0 - 1e-4 * alpha) * norm || tn <= threshold(ts) {
                temps = trial;
                last_step_k = alpha * step_max;
                (r, scale, norm) = (tr, ts, tn);
                accepted = true;
                break;
            }
        }
        if !accepted {
            return Err(invalid(
                "nonlinear thermal line search failed to reduce the residual",
            ));
        }
        history.push(norm);
    }
    Ok(NewtonOutcome {
        temps,
        residual: r,
        norm,
        tolerance_w: threshold(scale),
        iterations,
        halvings,
        converged_on_step,
        last_step_k,
        history,
    })
}

impl CoupledThermalProblem {
    /// [`Self::nonlinear_setup`] with the heat capacity assembled, for
    /// transient solves. Fails unless every material has `rho * cp > 0`.
    fn transient_nonlinear_setup(
        &self,
        limits: &MultiPhysicsConfig,
    ) -> Result<(Assembly, RadFaces, Vec<bool>), MultiPhysicsError> {
        // Assembly checks that rho and cp are finite and non-negative.
        let asm = self.assemble(limits, true)?;
        if self.materials.iter().any(|m| {
            let rho_cp = m.density_kg_m3 * m.specific_heat_j_kg_k;
            !(rho_cp.is_finite() && rho_cp > 0.0)
        }) {
            return Err(invalid("transient needs rho * cp > 0 for every material"));
        }
        let rad = self
            .radiation
            .iter()
            .map(|f| {
                f.validate()?;
                self.face_geometry(f.face)
            })
            .collect::<Result<RadFaces, _>>()?;
        if self.fixed.iter().any(|&(_, t)| t <= 0.0) {
            return Err(invalid(
                "nonlinear solve needs positive kelvin fixed temperatures",
            ));
        }
        let mut free = vec![true; asm.load.len()];
        for &(n, _) in &self.fixed {
            free[n] = false;
        }
        Ok((asm, rad, free))
    }

    /// Backward-Euler transient conduction with radiative faces, by damped
    /// Newton-Raphson at every step with default [`NonlinearThermalOptions`].
    /// Works without radiative faces too, where it matches
    /// [`Self::solve_transient`].
    pub fn solve_transient_nonlinear(
        &self,
        limits: &MultiPhysicsConfig,
        initial_k: &[f64],
        dt_s: f64,
        steps: usize,
    ) -> Result<Vec<NonlinearThermalSolution>, MultiPhysicsError> {
        self.solve_transient_nonlinear_with(
            limits,
            initial_k,
            dt_s,
            steps,
            &NonlinearThermalOptions::default(),
        )
    }

    /// [`Self::solve_transient_nonlinear`] with explicit Newton controls.
    ///
    /// Starts from `initial_k` (one finite positive kelvin value per node);
    /// fixed nodes take their fixed value from the first step. Step
    /// `k = 1..=steps` solves
    /// `f + (C / dt) T^{k-1} + r(T) - (K + C / dt) T = 0` on the free nodes,
    /// warm-started from `T^{k-1}`, and reports `time_s = k * dt_s`, the
    /// storage rate `sum_ij C_ij (T_j - T^{k-1}_j) / dt` and the Newton
    /// diagnostics of that step. The residual tolerance scale includes the
    /// `C / dt` terms.
    ///
    /// Fails closed (all [`MultiPhysicsError::InvalidParams`]) unless
    /// `dt_s` is finite and positive with a finite `1 / dt_s` and capacity
    /// operator, `steps >= 1`, every material has `rho * cp > 0`, fixed
    /// temperatures are positive kelvin and `opts.initial_k` is `None` (the
    /// start is `initial_k`); and on a non-finite (for example overflowing
    /// `T^4`) residual, a failed line search or no convergence within
    /// `max_iterations` at any step.
    pub fn solve_transient_nonlinear_with(
        &self,
        limits: &MultiPhysicsConfig,
        initial_k: &[f64],
        dt_s: f64,
        steps: usize,
        opts: &NonlinearThermalOptions,
    ) -> Result<Vec<NonlinearThermalSolution>, MultiPhysicsError> {
        if !(dt_s.is_finite() && dt_s > 0.0) || steps == 0 {
            return Err(invalid("transient needs dt > 0 and at least one step"));
        }
        if opts.initial_k.is_some() {
            return Err(invalid(
                "transient nonlinear solve starts from initial_k: opts.initial_k must be None",
            ));
        }
        check_options(opts)?;
        let (asm, rad, free) = self.transient_nonlinear_setup(limits)?;
        self.check_temps(initial_k)?;
        let inv_dt = 1.0 / dt_s;
        if !inv_dt.is_finite() {
            return Err(invalid("transient time step is too small"));
        }
        let mut op = asm.stiffness.clone();
        for (row, cap) in op.iter_mut().zip(&asm.capacity) {
            for (&j, &c) in cap {
                *row.entry(j).or_insert(0.0) += c * inv_dt;
            }
        }
        if op
            .iter()
            .flat_map(|row| row.values())
            .any(|a| !a.is_finite())
        {
            return Err(invalid("transient capacity operator C / dt is not finite"));
        }

        let mut old = initial_k.to_vec();
        let mut out = Vec::with_capacity(steps);
        for step in 1..=steps {
            let mut load = asm.load.clone();
            for (b, row) in load.iter_mut().zip(&asm.capacity) {
                *b += row.iter().map(|(&j, &c)| c * inv_dt * old[j]).sum::<f64>();
            }
            let mut start = old.clone();
            for &(node, t) in &self.fixed {
                start[node] = t;
            }
            let nt = damped_newton(self, &op, &load, &rad, &free, start, opts)?;
            let temps = nt.temps;
            let storage_rate_w: f64 = asm
                .capacity
                .iter()
                .flat_map(|row| row.iter().map(|(&j, &c)| c * (temps[j] - old[j]) * inv_dt))
                .sum();
            let reactions: Vec<f64> = self
                .fixed
                .iter()
                .map(|&(node, _)| -nt.residual[node])
                .collect();
            let radiation_heat_in_w: Vec<f64> = self
                .radiation
                .iter()
                .zip(&rad)
                .map(|(face, (nodes, area))| {
                    let w = area / nodes.len() as f64;
                    nodes
                        .iter()
                        .map(|&node| w * face.net_flux_in_w_m2(temps[node]))
                        .sum()
                })
                .collect();
            old.clone_from(&temps);
            let thermal = self.post_with_radiation(
                &asm,
                step as f64 * dt_s,
                temps,
                reactions,
                storage_rate_w,
                &radiation_heat_in_w,
            );
            out.push(NonlinearThermalSolution {
                thermal,
                radiation_heat_in_w,
                iterations: nt.iterations,
                step_halvings: nt.halvings,
                residual_norm_w: nt.norm,
                tolerance_w: nt.tolerance_w,
                converged_on_step: nt.converged_on_step,
                last_step_k: nt.last_step_k,
                residual_history_w: nt.history,
            });
        }
        Ok(out)
    }
}
